package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"log"
	"math"
	"math/big"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/gofiber/fiber/v2"
	"github.com/gofiber/fiber/v2/middleware/cors"
	"github.com/gofiber/fiber/v2/middleware/limiter"
	"github.com/gofiber/fiber/v2/middleware/recover"
	"github.com/joho/godotenv"
)

const (
	maxSourceBytes   = 256 << 10
	maxLatestBlocks  = 50
	cachedBlocks     = 4096
	parallelFetches  = 8
	defaultRpcURL    = "http://127.0.0.1:8080"
	defaultApiAddr   = "127.0.0.1:5050"
	defaultCorsAllow = "http://localhost:5173,http://127.0.0.1:5173"
)

// Addresses and hashes are both 0x + 64 lower-case hex characters.
var hex32Re = regexp.MustCompile(`^0x[0-9a-f]{64}$`)

type config struct {
	rpcURL         string
	corsOrigins    string
	trustedProxies []string
	contractsDir   string
}

type server struct {
	cfg     config
	node    *rpcClient
	sources sourceStore

	height     memo
	stats      memo
	validators memo
	mempool    memo
	blocks     *blockCache
}

// envOr returns the environment variable, or def when it is unset or empty.
func envOr(name, def string) string {
	if v := os.Getenv(name); v != "" {
		return v
	}
	return def
}

func splitList(s string) []string {
	var out []string
	for _, part := range strings.Split(s, ",") {
		if part = strings.TrimSpace(part); part != "" {
			out = append(out, part)
		}
	}
	return out
}

// normalize lower-cases an address or hash, and reports whether it is one.
func normalize(s string) (string, bool) {
	s = strings.ToLower(strings.TrimSpace(s))
	return s, hex32Re.MatchString(s)
}

// newServer builds the API. It is read-only apart from the faucet and contract
// verification, and must never accept private keys or seed phrases: wallets
// sign locally and submit the signed bytes to the node.
func newServer(cfg config, sources sourceStore) (*fiber.App, *server) {
	s := &server{
		cfg:        cfg,
		node:       newRpcClient(cfg.rpcURL),
		sources:    sources,
		height:     memo{ttl: time.Second},
		stats:      memo{ttl: 2 * time.Second},
		validators: memo{ttl: 2 * time.Second},
		mempool:    memo{ttl: time.Second},
		blocks:     newBlockCache(cachedBlocks),
	}
	app := fiber.New(fiber.Config{
		DisableStartupMessage: true,
		BodyLimit:             1024 * 1024,
		ReadTimeout:           15 * time.Second,
		// Behind a reverse proxy every visitor would share the proxy's address
		// and so one rate limit. The forwarded address is only believed when
		// the request comes from a proxy listed in THUNDER_TRUSTED_PROXIES.
		EnableTrustedProxyCheck: len(cfg.trustedProxies) > 0,
		TrustedProxies:          cfg.trustedProxies,
		ProxyHeader:             proxyHeader(cfg.trustedProxies),
		ErrorHandler: func(c *fiber.Ctx, err error) error {
			var fe *fiber.Error
			if errors.As(err, &fe) {
				return c.Status(fe.Code).JSON(fiber.Map{"error": fe.Message})
			}
			log.Printf("%s %s: %v", c.Method(), c.Path(), err)
			return c.Status(500).JSON(fiber.Map{"error": "Internal server error"})
		},
	})

	app.Use(recover.New())
	app.Use(cors.New(cors.Config{
		AllowOrigins: cfg.corsOrigins,
		AllowHeaders: "Origin, Content-Type, Accept",
	}))
	// Per client IP. Answers are cached, so this only bounds abuse.
	app.Use(rateLimit(300))

	s.routes(app)
	return app, s
}

func proxyHeader(trusted []string) string {
	if len(trusted) == 0 {
		return ""
	}
	return fiber.HeaderXForwardedFor
}

func rateLimit(perMinute int) fiber.Handler {
	return limiter.New(limiter.Config{
		Max:        perMinute,
		Expiration: time.Minute,
		LimitReached: func(c *fiber.Ctx) error {
			return fiber.NewError(fiber.StatusTooManyRequests, "Too many requests, try again in a minute")
		},
	})
}

// fail turns an error from the node into a response.
func fail(c *fiber.Ctx, err error) error {
	var node *rpcError
	switch {
	case errors.Is(err, errNodeUnavailable):
		return c.Status(fiber.StatusServiceUnavailable).JSON(fiber.Map{"error": "The node is unavailable"})
	case errors.As(err, &node) && strings.Contains(node.Message, "not found"):
		return c.Status(fiber.StatusNotFound).JSON(fiber.Map{"error": node.Message})
	case errors.As(err, &node):
		return c.Status(fiber.StatusBadRequest).JSON(fiber.Map{"error": node.Message})
	default:
		log.Printf("%s %s: %v", c.Method(), c.Path(), err)
		return c.Status(fiber.StatusBadGateway).JSON(fiber.Map{"error": "Unexpected answer from the node"})
	}
}

func sendRaw(c *fiber.Ctx, raw json.RawMessage) error {
	c.Set(fiber.HeaderContentType, fiber.MIMEApplicationJSON)
	return c.Send(raw)
}

// currentHeight returns the node's tip. It also notices when the node now
// serves another network (a reset testnet, or the RPC URL pointed at another
// chain): blocks cached from the old network would otherwise be shown for it.
func (s *server) currentHeight() (uint64, error) {
	raw, err := s.height.get(func() (json.RawMessage, error) { return s.node.call("thunder_nodeStatus", nil) })
	if err != nil {
		return 0, err
	}
	var h struct {
		Height    uint64 `json:"height"`
		NetworkID string `json:"network_id"`
	}
	if err := json.Unmarshal(raw, &h); err != nil {
		return 0, err
	}
	if s.blocks.useNetwork(h.NetworkID) {
		log.Printf("node now serves network %s: cached blocks dropped", h.NetworkID)
	}
	return h.Height, nil
}

// block returns a block, from the cache when it is below the tip.
func (s *server) block(height, tip uint64) (json.RawMessage, error) {
	if b, ok := s.blocks.get(height); ok {
		return b, nil
	}
	b, err := s.node.call("thunder_getBlock", map[string]any{"height": height})
	if err != nil {
		return nil, err
	}
	// The tip can still gain signatures; everything below it is final.
	if height < tip {
		s.blocks.put(height, b)
	}
	return b, nil
}

func (s *server) routes(app *fiber.App) {
	app.Get("/api/health", func(c *fiber.Ctx) error {
		if _, err := s.currentHeight(); err != nil {
			return c.Status(fiber.StatusServiceUnavailable).JSON(fiber.Map{"ok": false, "node": false})
		}
		return c.JSON(fiber.Map{"ok": true, "node": true})
	})

	app.Get("/api/stats", func(c *fiber.Ctx) error {
		raw, err := s.stats.get(s.fetchStats)
		if err != nil {
			return fail(c, err)
		}
		return sendRaw(c, raw)
	})

	// The newest blocks, or with ?before=H the ones below height H, so a
	// list can page back to genesis.
	app.Get("/api/blocks/latest", func(c *fiber.Ctx) error {
		// Every block not cached yet costs a call to the node.
		count := min(max(c.QueryInt("limit", 10), 1), maxLatestBlocks)
		tip, err := s.currentHeight()
		if err != nil {
			return fail(c, err)
		}
		top := tip
		if q := c.Query("before"); q != "" {
			before, err := strconv.ParseUint(q, 10, 64)
			if err != nil {
				return c.Status(400).JSON(fiber.Map{"error": "Invalid height"})
			}
			if before == 0 {
				return c.JSON(fiber.Map{"height": tip, "blocks": []json.RawMessage{}, "transactions": []json.RawMessage{}})
			}
			top = min(before-1, tip)
		}
		count = int(min(uint64(count), top+1))

		blocks := make([]json.RawMessage, count)
		errs := make([]error, count)
		var wg sync.WaitGroup
		slots := make(chan struct{}, parallelFetches)
		for i := range count {
			wg.Add(1)
			slots <- struct{}{}
			go func() {
				defer wg.Done()
				defer func() { <-slots }()
				blocks[i], errs[i] = s.block(top-uint64(i), tip)
			}()
		}
		wg.Wait()

		out := make([]json.RawMessage, 0, count)
		transactions := []json.RawMessage{}
		for i, b := range blocks {
			if errs[i] != nil {
				if errors.Is(errs[i], errNodeUnavailable) {
					return fail(c, errs[i])
				}
				continue // not stored on this node: show the others
			}
			var body struct {
				Transactions []json.RawMessage `json:"transactions"`
			}
			if json.Unmarshal(b, &body) == nil {
				transactions = append(transactions, body.Transactions...)
			}
			out = append(out, b)
		}
		return c.JSON(fiber.Map{"height": tip, "blocks": out, "transactions": transactions})
	})

	app.Get("/api/block/:height", func(c *fiber.Ctx) error {
		h, err := strconv.ParseUint(c.Params("height"), 10, 64)
		if err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid height"})
		}
		tip, err := s.currentHeight()
		if err != nil {
			return fail(c, err)
		}
		b, err := s.block(h, tip)
		if err != nil {
			return fail(c, err)
		}
		return sendRaw(c, b)
	})

	app.Get("/api/validators", func(c *fiber.Ctx) error {
		raw, err := s.validators.get(func() (json.RawMessage, error) { return s.node.call("thunder_getValidators", nil) })
		if err != nil {
			return fail(c, err)
		}
		return sendRaw(c, raw)
	})

	app.Get("/api/mempool", func(c *fiber.Ctx) error {
		raw, err := s.mempool.get(func() (json.RawMessage, error) { return s.node.call("thunder_getMempool", nil) })
		if err != nil {
			return fail(c, err)
		}
		var body struct {
			Mempool json.RawMessage `json:"mempool"`
		}
		if err := json.Unmarshal(raw, &body); err != nil || body.Mempool == nil {
			return sendRaw(c, json.RawMessage("[]"))
		}
		return sendRaw(c, body.Mempool)
	})

	app.Get("/api/tx/:hash", func(c *fiber.Ctx) error {
		hash, ok := normalize(c.Params("hash"))
		if !ok {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid transaction hash"})
		}
		raw, err := s.node.call("thunder_getTransactionByHash", map[string]any{"hash": hash})
		if err != nil {
			return fail(c, err)
		}
		return sendRaw(c, raw)
	})

	app.Get("/api/account/:address", func(c *fiber.Ctx) error {
		address, ok := normalize(c.Params("address"))
		if !ok {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid address"})
		}
		var account struct {
			Balance    string `json:"balance"`
			Nonce      uint64 `json:"nonce"`
			IsContract bool   `json:"is_contract"`
			CodeLength uint64 `json:"code_length"`
		}
		if err := s.node.callInto("thunder_getAccount", map[string]any{"address": address}, &account); err != nil {
			return fail(c, err)
		}
		var history struct {
			Transactions []json.RawMessage `json:"transactions"`
		}
		if err := s.node.callInto("thunder_getTransactionsByAddress", map[string]any{"address": address}, &history); err != nil {
			return fail(c, err)
		}
		if history.Transactions == nil {
			history.Transactions = []json.RawMessage{}
		}
		if account.Balance == "0" && account.Nonce == 0 && !account.IsContract && len(history.Transactions) == 0 {
			return c.Status(404).JSON(fiber.Map{"error": "This address has never been used"})
		}
		staking, err := s.staking(address)
		if err != nil {
			return fail(c, err)
		}
		return c.JSON(fiber.Map{
			"address":      address,
			"balance":      account.Balance, // nano-THDR, decimal string
			"nonce":        account.Nonce,
			"isContract":   account.IsContract,
			"codeLength":   account.CodeLength,
			"staking":      staking,
			"transactions": history.Transactions,
		})
	})

	app.Get("/api/code/:address", func(c *fiber.Ctx) error {
		address, ok := normalize(c.Params("address"))
		if !ok {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid address"})
		}
		raw, err := s.node.call("thunder_getCode", map[string]any{"address": address})
		if err != nil {
			return fail(c, err)
		}
		return sendRaw(c, raw)
	})

	app.Post("/api/contract/verify", rateLimit(10), func(c *fiber.Ctx) error {
		var req struct {
			Address    string `json:"address"`
			SourceCode string `json:"sourceCode"`
		}
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}
		address, ok := normalize(req.Address)
		if !ok {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid address"})
		}
		if strings.TrimSpace(req.SourceCode) == "" || len(req.SourceCode) > maxSourceBytes {
			return c.Status(400).JSON(fiber.Map{"error": fmt.Sprintf("Source code must be between 1 byte and %d KiB", maxSourceBytes>>10)})
		}
		verified, err := s.verify(address, req.SourceCode)
		if err != nil {
			return fail(c, err)
		}
		if !verified {
			return c.Status(400).JSON(fiber.Map{"error": "Source code does not match the deployed bytecode", "verified": false})
		}
		return c.JSON(fiber.Map{"verified": true})
	})

	app.Get("/api/contract/source/:address", func(c *fiber.Ctx) error {
		address, ok := normalize(c.Params("address"))
		if !ok {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid address"})
		}
		source, err := s.sources.load(address)
		if errors.Is(err, errNoSource) {
			return c.Status(404).JSON(fiber.Map{"error": "No verified source for this contract"})
		}
		if err != nil {
			return err
		}
		return c.JSON(fiber.Map{"address": address, "sourceCode": source})
	})

	// What the node's faucet allows: its largest payout, how long an address
	// waits between payouts and, for ?address=, how long that one still waits.
	app.Get("/api/faucet", func(c *fiber.Ctx) error {
		params := map[string]any{}
		if q := c.Query("address"); q != "" {
			address, ok := normalize(q)
			if !ok {
				return c.Status(400).JSON(fiber.Map{"error": "Invalid address"})
			}
			params["address"] = address
		}
		raw, err := s.node.call("thunder_faucetInfo", params)
		if err != nil {
			return fail(c, err)
		}
		return sendRaw(c, raw)
	})

	app.Post("/api/faucet", rateLimit(5), func(c *fiber.Ctx) error {
		var req struct {
			Address string          `json:"address"`
			Amount  json.RawMessage `json:"amount"`
		}
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}
		params := map[string]any{}
		// The amount is THDR, as "2.5" or 2.5; left out, the node pays its
		// largest amount. The node, which knows its limit, checks the rest.
		if len(req.Amount) > 0 && string(req.Amount) != "null" {
			nano, err := parseTHDR(req.Amount)
			if err != nil {
				return c.Status(400).JSON(fiber.Map{"error": err.Error()})
			}
			params["amount"] = strconv.FormatUint(nano, 10)
		}
		address, ok := normalize(req.Address)
		if !ok {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid address"})
		}
		params["address"] = address
		// The visitor, as the API sees it (behind THUNDER_TRUSTED_PROXIES,
		// the forwarded address): the node's per-client limit applies to
		// them, not to the API's own address.
		raw, err := s.node.callFor(c.IP(), "thunder_requestFaucet", params)
		if err != nil {
			return fail(c, err)
		}
		return sendRaw(c, raw)
	})
}

var thdrRe = regexp.MustCompile(`^(\d{0,11})(?:\.(\d{1,9}))?$`)

// parseTHDR reads an amount of THDR, given as a JSON string or number, into
// nano-THDR exactly: no float ever touches it, so 0.1 is 100000000.
func parseTHDR(raw json.RawMessage) (uint64, error) {
	text := strings.Trim(strings.TrimSpace(string(raw)), `"`)
	m := thdrRe.FindStringSubmatch(strings.TrimSpace(text))
	if m == nil || (m[1] == "" && m[2] == "") {
		return 0, fmt.Errorf("Amount must be a number of THDR with at most 9 decimals")
	}
	whole, _ := strconv.ParseUint("0"+m[1], 10, 64)
	frac, _ := strconv.ParseUint((m[2] + "000000000")[:9], 10, 64)
	const nanoPerTHDR = 1_000_000_000
	if whole > (math.MaxUint64-frac)/nanoPerTHDR {
		return 0, fmt.Errorf("Amount is too large")
	}
	nano := whole*nanoPerTHDR + frac
	if nano == 0 {
		return 0, fmt.Errorf("Amount must be more than 0 THDR")
	}
	return nano, nil
}

// staking is what an address has at stake: as a delegator, the validator it
// delegates to and what its share is worth; as a validator, its own stake and
// what others delegated to it. nil from a node that predates delegation.
func (s *server) staking(address string) (map[string]any, error) {
	var d struct {
		Delegation *struct {
			Validator string `json:"validator"`
			Amount    string `json:"amount"`
		} `json:"delegation"`
		DelegatedToIt      string `json:"delegated_to_it"`
		AcceptsDelegations bool   `json:"accepts_delegations"`
		CommissionPercent  uint64 `json:"commission_percent"`
	}
	if err := s.node.callInto("thunder_getDelegation", map[string]any{"address": address}, &d); err != nil {
		var node *rpcError
		if errors.As(err, &node) && node.Code == -32601 {
			return nil, nil // method not found: no delegation on this node
		}
		return nil, err
	}
	raw, err := s.validators.get(func() (json.RawMessage, error) { return s.node.call("thunder_getValidators", nil) })
	if err != nil {
		return nil, err
	}
	var vals struct {
		Validators []struct {
			Address   string `json:"address"`
			Stake     string `json:"stake"`
			Delegated string `json:"delegated"`
		} `json:"validators"`
	}
	if err := json.Unmarshal(raw, &vals); err != nil {
		return nil, err
	}
	// The node's stake is the validator's weight: its own coins plus what
	// was delegated to it.
	own := new(big.Int)
	for _, v := range vals.Validators {
		if strings.EqualFold(v.Address, address) {
			stake, ok1 := new(big.Int).SetString(v.Stake, 10)
			delegated, ok2 := new(big.Int).SetString(orZero(v.Delegated), 10)
			if !ok1 || !ok2 {
				return nil, fmt.Errorf("invalid stake %q, %q", v.Stake, v.Delegated)
			}
			own.Sub(stake, delegated)
		}
	}
	var delegation any
	if d.Delegation != nil {
		delegation = map[string]any{"validator": d.Delegation.Validator, "amount": d.Delegation.Amount}
	}
	return map[string]any{
		"ownStake":           own.String(), // nano-THDR
		"delegatedToIt":      orZero(d.DelegatedToIt),
		"acceptsDelegations": d.AcceptsDelegations,
		"commissionPercent":  d.CommissionPercent,
		"delegation":         delegation,
	}, nil
}

// rawOrNull passes a node's JSON value on, or null when it sent none.
func rawOrNull(raw json.RawMessage) json.RawMessage {
	if len(raw) == 0 {
		return json.RawMessage("null")
	}
	return raw
}

func orZero(amount string) string {
	if amount == "" {
		return "0"
	}
	return amount
}

// fetchStats summarises the node for the explorer's header.
func (s *server) fetchStats() (json.RawMessage, error) {
	var status struct {
		ChainID       uint64 `json:"chain_id"`
		NetworkID     string `json:"network_id"`
		Height        uint64 `json:"height"`
		Epoch         uint64 `json:"epoch"`
		Round         uint64 `json:"round"`
		Mempool       uint64 `json:"mempool"`
		Peers         uint64 `json:"peers"`
		CommitteeSize uint64 `json:"committee_size"`
	}
	if err := s.node.callInto("thunder_nodeStatus", nil, &status); err != nil {
		return nil, err
	}
	var vals struct {
		Validators []struct {
			Stake string `json:"stake"`
		} `json:"validators"`
		Slashed []string `json:"slashed"`
	}
	if err := s.node.callInto("thunder_getValidators", nil, &vals); err != nil {
		return nil, err
	}
	// The rules come from the network's genesis.
	var info struct {
		// null when the network does not limit delegations.
		ValidatorShareCap json.RawMessage `json:"validator_share_cap"`
		Params            struct {
			MinStake        string `json:"min_stake"`
			EpochRounds     uint64 `json:"epoch_rounds"`
			BlockSubsidy    string `json:"block_subsidy"`
			SlashPercent    uint64 `json:"slash_percent"`
			UnbondingEpochs uint64 `json:"unbonding_epochs"`
			// Absent on nodes that predate them.
			Treasury                    *string `json:"treasury"`
			DeveloperSharePercent       *uint64 `json:"developer_share_percent"`
			DelegationCommissionPercent *uint64 `json:"delegation_commission_percent"`
		} `json:"params"`
	}
	if err := s.node.callInto("thunder_getSystemInfo", nil, &info); err != nil {
		return nil, err
	}
	total := new(big.Int)
	for _, v := range vals.Validators {
		stake, ok := new(big.Int).SetString(v.Stake, 10)
		if !ok {
			return nil, fmt.Errorf("invalid stake %q", v.Stake)
		}
		total.Add(total, stake)
	}
	return json.Marshal(map[string]any{
		"chainId":           status.ChainID,
		"networkId":         status.NetworkID,
		"blockHeight":       status.Height,
		"epoch":             status.Epoch,
		"round":             status.Round,
		"mempool":           status.Mempool,
		"peers":             status.Peers,
		"committeeSize":     status.CommitteeSize,
		"activeValidators":  len(vals.Validators),
		"slashedValidators": len(vals.Slashed),
		"totalStaked":       total.String(), // nano-THDR
		"validatorShareCap": rawOrNull(info.ValidatorShareCap),
		"params": map[string]any{
			"minStake":        info.Params.MinStake, // nano-THDR
			"epochRounds":     info.Params.EpochRounds,
			"blockSubsidy":    info.Params.BlockSubsidy, // nano-THDR
			"slashPercent":    info.Params.SlashPercent,
			"unbondingEpochs": info.Params.UnbondingEpochs,
			// null: no treasury, so its half of the block income is burned.
			"treasury":                    info.Params.Treasury,
			"developerSharePercent":       info.Params.DeveloperSharePercent,
			"delegationCommissionPercent": info.Params.DelegationCommissionPercent,
		},
	})
}

// verify asks the node whether source compiles to the code at address, and
// stores it only if so.
func (s *server) verify(address, source string) (bool, error) {
	var res struct {
		Verified bool `json:"verified"`
	}
	if err := s.node.callInto("thunder_verifyContract", map[string]any{"address": address, "source": source}, &res); err != nil {
		return false, err
	}
	if !res.Verified {
		return false, nil
	}
	return true, s.sources.save(address, source)
}

// verifySystemContracts offers the node the repository's source of each
// system contract. A source is only shown as verified if the node agrees
// that it compiles to the deployed code.
func (s *server) verifySystemContracts(attempts int, wait time.Duration) {
	var info struct {
		SystemContracts map[string]string `json:"system_contracts"`
	}
	var err error
	for i := 0; i < attempts; i++ {
		if err = s.node.callInto("thunder_getSystemInfo", nil, &info); err == nil {
			break
		}
		time.Sleep(wait)
	}
	if err != nil {
		log.Printf("system contracts not verified: %v", err)
		return
	}
	var files []string
	_ = filepath.WalkDir(s.cfg.contractsDir, func(path string, d fs.DirEntry, err error) error {
		if err == nil && !d.IsDir() && strings.HasSuffix(d.Name(), ".ths") {
			files = append(files, path)
		}
		return nil
	})
	for name, address := range info.SystemContracts {
		address, ok := normalize(address)
		if !ok {
			continue
		}
		// File names need not match contract names: the node decides which
		// source, if any, compiles to the deployed code. The likely one first.
		sort.SliceStable(files, func(i, j int) bool {
			return strings.EqualFold(filepath.Base(files[i]), name+".ths") && !strings.EqualFold(filepath.Base(files[j]), name+".ths")
		})
		found := false
		for _, path := range files {
			source, err := os.ReadFile(path)
			if err != nil {
				continue
			}
			verified, err := s.verify(address, string(source))
			if err != nil {
				log.Printf("system contract %s: %v", name, err)
				break
			}
			if verified {
				log.Printf("system contract %s at %s verified with %s", name, address, path)
				found = true
				break
			}
		}
		if !found {
			log.Printf("system contract %s: no source in %s matches the deployed code", name, s.cfg.contractsDir)
		}
	}
}

func main() {
	// Run from this folder; .env is in the repository root.
	_ = godotenv.Load("../../../.env")

	db := dbConfig{
		user:     envOr("DB_USER", "thunder"),
		password: os.Getenv("DB_PASSWORD"),
		name:     envOr("DB_NAME", "thunder_db"),
		host:     envOr("DB_HOST", "127.0.0.1"),
		port:     envOr("DB_PORT", "5432"),
		sslMode:  os.Getenv("DB_SSLMODE"),
	}
	log.Printf("connecting to PostgreSQL %s", db)
	sources, closeStore := openStore(db)
	defer closeStore()

	cfg := config{
		rpcURL:         envOr("THUNDER_RPC_URL", defaultRpcURL),
		corsOrigins:    envOr("THUNDER_CORS_ORIGINS", defaultCorsAllow),
		trustedProxies: splitList(os.Getenv("THUNDER_TRUSTED_PROXIES")),
		contractsDir:   envOr("THUNDER_CONTRACTS_DIR", "../../../Core-Engine/contracts"),
	}
	app, s := newServer(cfg, sources)
	go s.verifySystemContracts(20, 3*time.Second)

	// Local only by default; put a TLS reverse proxy in front to publish it.
	addr := envOr("THUNDER_API_ADDR", defaultApiAddr)
	log.Printf("ThunderScan API listening on %s, node at %s", addr, cfg.rpcURL)
	if err := app.Listen(addr); err != nil {
		log.Fatalf("startup error: %v", err)
	}
}
