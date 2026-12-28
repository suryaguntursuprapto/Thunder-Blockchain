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
	f.mu.Unlock()
	result := ""
	switch req.Method {
	case "thunder_blockNumber":
		result = `{"height":30}`
	case "thunder_getBlock":
		h := uint64(req.Params["height"].(float64))
		result = fmt.Sprintf(`{"height":%d,"transactions":[{"hash":"0x%02x","value":"%s"}]}`, h, h, bigValue)
	case "thunder_nodeStatus":
		result = `{"height":30,"epoch":2,"round":7,"mempool":1,"peers":3,"committee_size":2}`
	case "thunder_getValidators":
		result = `{"validators":[{"stake":"9007199254740993"},{"stake":"1"}],"epoch":2,"slashed":["0xaa"]}`
	case "thunder_getSystemInfo":
		result = `{"system_contracts":{"Good":"0x` + strings.Repeat("AB", 32) + `","Bad":"0x` + strings.Repeat("cd", 32) + `"}}`
	case "thunder_verifyContract":
		// The code at 0xcdcd… comes from no source the tests have.
		matches := req.Params["source"] == f.goodSource && req.Params["address"] != "0x"+strings.Repeat("cd", 32)
		result = fmt.Sprintf(`{"verified":%t}`, matches)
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

// Over the cap, so the request is refused before it reaches a node.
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
	if got := node.count("thunder_blockNumber"); got != 1 {
		t.Errorf("%d height calls, want 1", got)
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
