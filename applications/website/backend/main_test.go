package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/gofiber/fiber/v2"
)

const testOrigin = "http://localhost:5173"

// More than 2^53: a float64 anywhere on the way would change it.
const bigValue = "18446744073709551615"

func testConfig(rpcURL string) config {
	return config{rpcURL: rpcURL, corsOrigins: testOrigin}
}

// fakeNode answers JSON-RPC like a node at height 30, and counts calls.
type fakeNode struct {
	mu    sync.Mutex
	calls map[string]int
	// Source the node accepts as matching any contract.
	goodSource string
	// Parameters of the last call of each method.
	params map[string]map[string]any
	// Byte the network id and block hashes are made of; 0 means 0x5b.
	network byte
	// Answer like a node from before delegation existed.
	noDelegation bool
	// X-Forwarded-For of the last call of each method.
	forwarded map[string]string
}

// switchNetwork makes the node answer for another network, as when a testnet
// is reset behind the same RPC URL.
func (f *fakeNode) switchNetwork(b byte) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.network = b
}

func (f *fakeNode) count(method string) int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.calls[method]
}

func (f *fakeNode) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Method string         `json:"method"`
		Params map[string]any `json:"params"`
	}
	_ = json.NewDecoder(r.Body).Decode(&req)
	f.mu.Lock()
	f.calls[req.Method]++
	if f.params == nil {
		f.params = map[string]map[string]any{}
	}
	f.params[req.Method] = req.Params
	if f.forwarded == nil {
		f.forwarded = map[string]string{}
	}
	f.forwarded[req.Method] = r.Header.Get("X-Forwarded-For")
	network, noDelegation := f.network, f.noDelegation
	f.mu.Unlock()
	if network == 0 {
		network = 0x5b
	}
	networkID := "0x" + strings.Repeat(fmt.Sprintf("%02x", network), 32)
	result := ""
	switch req.Method {
	case "thunder_blockNumber":
		result = `{"height":30}`
	case "thunder_getBlock":
		h := uint64(req.Params["height"].(float64))
		result = fmt.Sprintf(`{"height":%d,"network":"%s","transactions":[{"hash":"0x%02x","value":"%s"}]}`, h, networkID, h, bigValue)
	case "thunder_nodeStatus":
		result = `{"chain_id":4242,"network_id":"` + networkID + `","height":30,"epoch":2,"round":7,"mempool":1,"peers":3,"committee_size":2}`
	case "thunder_getValidators":
		// The first validator's weight includes 1000 nano-THDR delegated to it.
		result = `{"validators":[{"address":"0x` + strings.Repeat("aa", 32) + `","stake":"9007199254740993","delegated":"1000"},{"address":"0x` + strings.Repeat("bb", 32) + `","stake":"1"}],"epoch":2,"slashed":["0xaa"]}`
	case "thunder_getDelegation":
		if noDelegation {
			_, _ = io.WriteString(w, `{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"method 'thunder_getDelegation' not found"}}`)
			return
		}
		if req.Params["address"] == "0x"+strings.Repeat("aa", 32) {
			result = `{"delegation":null,"delegated_to_it":"1000","accepts_delegations":true,"commission_percent":10}`
		} else {
			result = `{"delegation":{"validator":"0x` + strings.Repeat("aa", 32) + `","amount":"` + bigValue + `","shares":"5"},"delegated_to_it":"0","accepts_delegations":false,"commission_percent":10}`
		}
	case "thunder_getSystemInfo":
		result = `{"chain_id":4242,"validator_share_cap":{"percent":33,"min_validators":4,"applies":true},"params":{"min_stake":"1000000000000","epoch_rounds":10,"block_subsidy":"10000000","slash_percent":10,"unbonding_epochs":2,"developer_share_percent":20,"delegation_commission_percent":10},"system_contracts":{"Good":"0x` + strings.Repeat("AB", 32) + `","Bad":"0x` + strings.Repeat("cd", 32) + `"}}`
	case "thunder_verifyContract":
		// The code at 0xcdcd… comes from no source the tests have.
		matches := req.Params["source"] == f.goodSource && req.Params["address"] != "0x"+strings.Repeat("cd", 32)
		result = fmt.Sprintf(`{"verified":%t}`, matches)
	case "thunder_faucetInfo":
		result = `{"enabled":true,"max_amount":"2500000000","cooldown_secs":0,"balance":"18446744073709551615","wait_secs":null}`
	case "thunder_requestFaucet":
		result = `{"tx_hash":"0x` + strings.Repeat("ef", 32) + `","amount":"` + fmt.Sprint(req.Params["amount"]) + `"}`
	case "thunder_getTransactionByHash":
		_, _ = io.WriteString(w, `{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"transaction not found"}}`)
		return
	default:
		result = `{}`
	}
	_, _ = io.WriteString(w, `{"jsonrpc":"2.0","id":1,"result":`+result+`}`)
}

func withNode(t *testing.T) (*fiber.App, *server, *fakeNode) {
	t.Helper()
	node := &fakeNode{calls: map[string]int{}, goodSource: "good"}
	rpc := httptest.NewServer(node)
	t.Cleanup(rpc.Close)
	app, s := newServer(testConfig(rpc.URL), newMemStore())
	return app, s, node
}

func do(t *testing.T, app *fiber.App, method, path, body string, header ...string) (int, string) {
	t.Helper()
	req := httptest.NewRequest(method, path, strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	for i := 0; i+1 < len(header); i += 2 {
		req.Header.Set(header[i], header[i+1])
	}
	res, err := app.Test(req, -1)
	if err != nil {
		t.Fatal(err)
	}
	b, _ := io.ReadAll(res.Body)
	return res.StatusCode, string(b)
}

// Keys must stay in the wallet: these endpoints used to receive them.
func TestKeyTakingEndpointsAreGone(t *testing.T) {
	app, _, _ := withNode(t)
	for _, path := range []string{
		"/api/tx/send", "/api/tx/stake", "/api/tx/unstake", "/api/tx/deploy", "/api/tx/call",
		"/api/wallet/derive-address", "/api/wallet/generate-seed",
	} {
		if got, _ := do(t, app, "POST", path, "{}"); got != 404 && got != 405 {
			t.Errorf("POST %s = %d, want 404 or 405", path, got)
		}
	}
}

func TestCorsOnlyAllowsConfiguredOrigins(t *testing.T) {
	app, _, _ := withNode(t)
	for origin, want := range map[string]string{testOrigin: testOrigin, "https://evil.example": ""} {
		req := httptest.NewRequest("OPTIONS", "/api/faucet", nil)
		req.Header.Set("Origin", origin)
		req.Header.Set("Access-Control-Request-Method", "POST")
		res, err := app.Test(req, -1)
		if err != nil {
			t.Fatal(err)
		}
		if got := res.Header.Get("Access-Control-Allow-Origin"); got != want {
			t.Errorf("origin %s: allowed %q, want %q", origin, got, want)
		}
	}
}

// An address no node accepts, so the request is refused before it reaches one.
const overCap = `{"address":"0x00","amount":5000}`

func TestFaucetIsRateLimited(t *testing.T) {
	app, _, _ := withNode(t)
	for i := 0; i < 5; i++ {
		if got, _ := do(t, app, "POST", "/api/faucet", overCap); got != 400 {
			t.Fatalf("request %d = %d, want 400", i, got)
		}
	}
	if got, _ := do(t, app, "POST", "/api/faucet", overCap); got != 429 {
		t.Fatalf("sixth request = %d, want 429", got)
	}
}

func TestForwardedAddressIsOnlyBelievedFromTrustedProxies(t *testing.T) {
	for _, trusted := range []bool{false, true} {
		cfg := testConfig("http://127.0.0.1:1")
		if trusted {
			cfg.trustedProxies = []string{"0.0.0.0"} // app.Test's client address
		}
		app, _ := newServer(cfg, newMemStore())
		var last int
		for i := 0; i < 6; i++ {
			last, _ = do(t, app, "POST", "/api/faucet", overCap, "X-Forwarded-For", fmt.Sprintf("203.0.113.%d", i))
		}
		// Six visitors behind a trusted proxy each get their own limit; a
		// header from anyone else is ignored, so it is one client.
		if want := map[bool]int{false: 429, true: 400}[trusted]; last != want {
			t.Errorf("trusted=%v: sixth request = %d, want %d", trusted, last, want)
		}
	}
}

func TestPanicsDoNotLeakOrKillTheServer(t *testing.T) {
	app, _, _ := withNode(t)
	app.Get("/panic", func(*fiber.Ctx) error { panic("secret detail") })
	code, body := do(t, app, "GET", "/panic", "")
	if code != 500 || strings.Contains(body, "secret") {
		t.Fatalf("got %d %s", code, body)
	}
}

func TestAnUnreachableNodeIsReportedNotHidden(t *testing.T) {
	app, _ := newServer(testConfig("http://127.0.0.1:1"), newMemStore())
	for _, path := range []string{"/api/stats", "/api/blocks/latest", "/api/validators", "/api/mempool", "/api/health"} {
		if code, body := do(t, app, "GET", path, ""); code != 503 {
			t.Errorf("%s = %d %s, want 503", path, code, body)
		}
	}
}

func TestLatestBlocksAreExactAndCached(t *testing.T) {
	app, _, node := withNode(t)
	for i := 0; i < 5; i++ {
		code, body := do(t, app, "GET", "/api/blocks/latest?limit=50", "")
		if code != 200 {
			t.Fatalf("got %d %s", code, body)
		}
		var res struct {
			Blocks       []json.RawMessage `json:"blocks"`
			Transactions []struct {
				Value string `json:"value"`
			} `json:"transactions"`
		}
		if err := json.Unmarshal([]byte(body), &res); err != nil {
			t.Fatal(err)
		}
		// Heights 30 down to 0.
		if len(res.Blocks) != 31 || len(res.Transactions) != 31 || res.Transactions[0].Value != bigValue {
			t.Fatalf("got %d blocks, %d txs, value %s", len(res.Blocks), len(res.Transactions), res.Transactions[0].Value)
		}
	}
	// 31 blocks once, plus the tip on each request; the height once.
	if got := node.count("thunder_getBlock"); got > 35 {
		t.Errorf("%d block calls for 5 requests", got)
	}
	if got := node.count("thunder_nodeStatus"); got != 1 {
		t.Errorf("%d height calls, want 1", got)
	}
}

// Heights only mean something within one network: when the node behind the
// URL is reset, the explorer must stop showing the old network's blocks.
func TestCachedBlocksAreDroppedWhenTheNetworkChanges(t *testing.T) {
	app, s, node := withNode(t)
	networkOf := func(height int) string {
		t.Helper()
		code, body := do(t, app, "GET", fmt.Sprintf("/api/block/%d", height), "")
		if code != 200 {
			t.Fatalf("got %d %s", code, body)
		}
		var b struct {
			Network string `json:"network"`
		}
		if err := json.Unmarshal([]byte(body), &b); err != nil {
			t.Fatal(err)
		}
		return b.Network
	}
	old := networkOf(3)
	if again := networkOf(3); again != old {
		t.Fatalf("cached block changed: %s then %s", old, again)
	}
	before := node.count("thunder_getBlock")

	node.switchNetwork(0x77)
	time.Sleep(1100 * time.Millisecond) // the height is remembered for a second
	want := "0x" + strings.Repeat("77", 32)
	if got := networkOf(3); got != want {
		t.Fatalf("block 3 still from %s after the reset, want %s", got, want)
	}
	if node.count("thunder_getBlock") == before {
		t.Error("block 3 was not fetched again from the new network")
	}
	// The same network again: the cache is kept.
	if s.blocks.useNetwork(want) {
		t.Error("the cache was dropped without a change of network")
	}
}

func TestStatsAreComputedNotMadeUp(t *testing.T) {
	app, _, _ := withNode(t)
	code, body := do(t, app, "GET", "/api/stats", "")
	if code != 200 {
		t.Fatalf("got %d %s", code, body)
	}
	var stats map[string]any
	if err := json.Unmarshal([]byte(body), &stats); err != nil {
		t.Fatal(err)
	}
	if _, ok := stats["price"]; ok {
		t.Error("there is no market price to show")
	}
	if stats["totalStaked"] != "9007199254740994" || stats["activeValidators"] != 2.0 ||
		stats["slashedValidators"] != 1.0 || stats["peers"] != 3.0 || stats["epoch"] != 2.0 {
		t.Errorf("stats = %v", stats)
	}
	params, _ := stats["params"].(map[string]any)
	if stats["chainId"] != 4242.0 || stats["networkId"] != "0x"+strings.Repeat("5b", 32) ||
		params["minStake"] != "1000000000000" || params["epochRounds"] != 10.0 ||
		params["blockSubsidy"] != "10000000" || params["slashPercent"] != 10.0 ||
		params["unbondingEpochs"] != 2.0 {
		t.Errorf("network and its rules = %v", stats)
	}
	cap, _ := stats["validatorShareCap"].(map[string]any)
	if cap["percent"] != 33.0 || cap["applies"] != true {
		t.Errorf("validator share cap = %v", stats["validatorShareCap"])
	}
	// No treasury in this genesis: its half of the income is burned.
	if params["developerSharePercent"] != 20.0 || params["delegationCommissionPercent"] != 10.0 ||
		params["treasury"] != nil {
		t.Errorf("fee rules = %v", params)
	}
}

func TestAccountsShowWhatTheyHaveAtStake(t *testing.T) {
	app, _, node := withNode(t)
	staking := func(address string) map[string]any {
		t.Helper()
		code, body := do(t, app, "GET", "/api/account/"+address, "")
		if code != 200 {
			t.Fatalf("got %d %s", code, body)
		}
		var res struct {
			Staking map[string]any `json:"staking"`
		}
		if err := json.Unmarshal([]byte(body), &res); err != nil {
			t.Fatal(err)
		}
		return res.Staking
	}
	validator := staking("0x" + strings.Repeat("aa", 32))
	// Its weight less what was delegated to it.
	if validator["ownStake"] != "9007199254739993" || validator["delegatedToIt"] != "1000" ||
		validator["acceptsDelegations"] != true || validator["commissionPercent"] != 10.0 || validator["delegation"] != nil {
		t.Errorf("validator = %v", validator)
	}
	delegator := staking("0x" + strings.Repeat("cc", 32))
	d, _ := delegator["delegation"].(map[string]any)
	if delegator["ownStake"] != "0" || d["validator"] != "0x"+strings.Repeat("aa", 32) || d["amount"] != bigValue {
		t.Errorf("delegator = %v", delegator)
	}
	// A node without delegation still shows the account.
	node.mu.Lock()
	node.noDelegation = true
	node.mu.Unlock()
	if got := staking("0x" + strings.Repeat("cc", 32)); got != nil {
		t.Errorf("staking from an old node = %v", got)
	}
}

func TestInputsAreCheckedAndNodeErrorsKeepTheirMeaning(t *testing.T) {
	app, _, _ := withNode(t)
	for path, want := range map[string]int{
		"/api/account/0x12":                    400,
		"/api/code/nonsense":                   400,
		"/api/tx/0x1234":                       400,
		"/api/block/-1":                        400,
		"/api/tx/0x" + strings.Repeat("A", 64): 404,
		"/api/contract/source/0x" + strings.Repeat("1", 64): 404,
	} {
		if code, body := do(t, app, "GET", path, ""); code != want {
			t.Errorf("%s = %d %s, want %d", path, code, body, want)
		}
	}
}

func TestOnlySourcesTheNodeVerifiedAreStored(t *testing.T) {
	app, s, _ := withNode(t)
	upper := "0x" + strings.Repeat("AB", 32)
	lower := strings.ToLower(upper)

	if code, _ := do(t, app, "POST", "/api/contract/verify", `{"address":"`+upper+`","sourceCode":"bad"}`); code != 400 {
		t.Fatalf("a wrong source was accepted: %d", code)
	}
	if code, _ := do(t, app, "GET", "/api/contract/source/"+lower, ""); code != 404 {
		t.Fatalf("a wrong source was stored: %d", code)
	}
	if code, body := do(t, app, "POST", "/api/contract/verify", `{"address":"`+upper+`","sourceCode":"good"}`); code != 200 {
		t.Fatalf("got %d %s", code, body)
	}
	// Found whatever the case it is asked for in.
	if code, body := do(t, app, "GET", "/api/contract/source/"+upper, ""); code != 200 || !strings.Contains(body, `"good"`) {
		t.Fatalf("got %d %s", code, body)
	}

	// System contracts: only the source that matches is marked verified.
	dir := t.TempDir()
	// The file name of Good's source does not match the contract's name.
	for name, source := range map[string]string{"good-contract": "good", "Bad": "not what is deployed"} {
		if err := os.WriteFile(filepath.Join(dir, name+".ths"), []byte(source), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	s.sources = newMemStore()
	s.cfg.contractsDir = dir
	s.verifySystemContracts(1, time.Millisecond)
	if _, err := s.sources.load(lower); err != nil {
		t.Error("the matching system contract was not verified")
	}
	if _, err := s.sources.load("0x" + strings.Repeat("cd", 32)); err == nil {
		t.Error("a system contract was marked verified without matching")
	}
}

func TestDatabaseConnectionString(t *testing.T) {
	local := dbConfig{user: "thunder", password: "p@ss word'", name: "db", host: "127.0.0.1", port: "5432"}
	if got := local.connString(); !strings.Contains(got, "sslmode=disable") || !strings.Contains(got, "p%40ss%20word%27") {
		t.Errorf("local: %s", got)
	}
	remote := dbConfig{user: "u", name: "db", host: "db.internal", port: "5432"}
	if got := remote.connString(); !strings.Contains(got, "sslmode=require") {
		t.Errorf("remote: %s", got)
	}
	remote.sslMode = "verify-full"
	if got := remote.connString(); !strings.Contains(got, "sslmode=verify-full") {
		t.Errorf("explicit: %s", got)
	}
}

func TestFaucetAmountsAreExact(t *testing.T) {
	for in, want := range map[string]uint64{
		`"1000"`: 1000_000_000_000, `2.5`: 2_500_000_000, `"0.1"`: 100_000_000, `".5"`: 500_000_000,
		`"0.000000001"`: 1, `" 7 "`: 7_000_000_000, `"18446744073.709551615"`: 18446744073709551615,
	} {
		if got, err := parseTHDR(json.RawMessage(in)); err != nil || got != want {
			t.Errorf("%s = %d, %v; want %d", in, got, err, want)
		}
	}
	for _, in := range []string{`"0"`, `0`, `"-1"`, `"1.0000000001"`, `"1e3"`, `"abc"`, `""`, `"."`, `"18446744073.709551616"`, `"99999999999"`, `true`} {
		if got, err := parseTHDR(json.RawMessage(in)); err == nil {
			t.Errorf("%s = %d, want an error", in, got)
		}
	}
}

func TestFaucetPassesTheExactAmountToTheNode(t *testing.T) {
	app, _, node := withNode(t)
	address := "0x" + strings.Repeat("AB", 32)
	code, body := do(t, app, "POST", "/api/faucet", `{"address":"`+address+`","amount":"0.1"}`)
	if code != 200 || !strings.Contains(body, `"amount":"100000000"`) {
		t.Fatalf("got %d %s", code, body)
	}
	got := node.params["thunder_requestFaucet"]
	if got["amount"] != "100000000" || got["address"] != strings.ToLower(address) {
		t.Fatalf("node got %v", got)
	}
	// Without an amount the node decides: its largest payout.
	if code, _ := do(t, app, "POST", "/api/faucet", `{"address":"`+address+`"}`); code != 200 {
		t.Fatalf("no amount: %d", code)
	}
	if _, sent := node.params["thunder_requestFaucet"]["amount"]; sent {
		t.Fatal("an amount was made up for the node")
	}
	// The node limits each visitor, so it is told who asked; the API's own
	// calls name nobody.
	if got := node.forwarded["thunder_requestFaucet"]; got == "" || strings.Contains(got, ",") {
		t.Fatalf("faucet request forwarded for %q", got)
	}
	if got := node.forwarded["thunder_faucetInfo"]; got != "" {
		t.Fatalf("an API call was forwarded for %q", got)
	}
	if code, body := do(t, app, "POST", "/api/faucet", `{"address":"`+address+`","amount":"1.5e3"}`); code != 400 || !strings.Contains(body, "9 decimals") {
		t.Fatalf("bad amount: %d %s", code, body)
	}
}

func TestFaucetLimitsComeFromTheNode(t *testing.T) {
	app, _, node := withNode(t)
	code, body := do(t, app, "GET", "/api/faucet", "")
	if code != 200 || !strings.Contains(body, `"max_amount":"2500000000"`) || !strings.Contains(body, `"balance":"18446744073709551615"`) {
		t.Fatalf("got %d %s", code, body)
	}
	address := "0x" + strings.Repeat("cd", 32)
	if code, _ := do(t, app, "GET", "/api/faucet?address="+address, ""); code != 200 || node.params["thunder_faucetInfo"]["address"] != address {
		t.Fatalf("address not passed on: %d %v", code, node.params["thunder_faucetInfo"])
	}
	if code, _ := do(t, app, "GET", "/api/faucet?address=nope", ""); code != 400 {
		t.Fatalf("bad address = %d, want 400", code)
	}
}

func TestBlocksPageBackToGenesis(t *testing.T) {
	app, _, _ := withNode(t)
	heights := func(path string) []uint64 {
		t.Helper()
		code, body := do(t, app, "GET", path, "")
		if code != 200 {
			t.Fatalf("%s: %d %s", path, code, body)
		}
		var res struct {
			Height uint64 `json:"height"`
			Blocks []struct {
				Height uint64 `json:"height"`
			} `json:"blocks"`
		}
		if err := json.Unmarshal([]byte(body), &res); err != nil || res.Height != 30 {
			t.Fatalf("%s: %v %s", path, err, body)
		}
		out := []uint64{}
		for _, b := range res.Blocks {
			out = append(out, b.Height)
		}
		return out
	}
	if got := heights("/api/blocks/latest?limit=3&before=10"); fmt.Sprint(got) != "[9 8 7]" {
		t.Errorf("before=10: %v", got)
	}
	if got := heights("/api/blocks/latest?limit=5&before=2"); fmt.Sprint(got) != "[1 0]" {
		t.Errorf("before=2: %v", got)
	}
	if got := heights("/api/blocks/latest?before=0"); len(got) != 0 {
		t.Errorf("before=0: %v", got)
	}
	// Past the tip: the newest blocks.
	if got := heights("/api/blocks/latest?limit=2&before=999"); fmt.Sprint(got) != "[30 29]" {
		t.Errorf("before=999: %v", got)
	}
	if code, _ := do(t, app, "GET", "/api/blocks/latest?before=x", ""); code != 400 {
		t.Errorf("before=x: %d", code)
	}
}
