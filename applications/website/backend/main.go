package main

import (
	"bytes"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"time"

	"github.com/gofiber/fiber/v2"
	"github.com/gofiber/fiber/v2/middleware/cors"
	"github.com/gofiber/fiber/v2/middleware/limiter"
	"github.com/gofiber/fiber/v2/middleware/recover"
	"github.com/joho/godotenv"
	_ "github.com/lib/pq"
)

var db *sql.DB

const rpcURL = "http://127.0.0.1:8080"

type RpcRequest struct {
	JsonRpc string      `json:"jsonrpc"`
	Method  string      `json:"method"`
	Params  interface{} `json:"params"`
	ID      int         `json:"id"`
}

func fetchRpc(method string, params interface{}) (map[string]interface{}, error) {
	if params == nil {
		params = make(map[string]interface{})
	}

	reqBody := RpcRequest{
		JsonRpc: "2.0",
		Method:  method,
		Params:  params,
		ID:      1,
	}

	b, err := json.Marshal(reqBody)
	if err != nil {
		return nil, err
	}

	client := &http.Client{Timeout: 5 * time.Second}
	resp, err := client.Post(rpcURL, "application/json", bytes.NewBuffer(b))
	if err != nil {
		log.Printf("rpc %s: %v", method, err) // keep internals out of responses
		return nil, errors.New("the node is unavailable")
	}
	defer resp.Body.Close()

	bodyBytes, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, err
	}

	var result map[string]interface{}
	if err := json.Unmarshal(bodyBytes, &result); err != nil {
		return nil, err
	}

	if result["result"] != nil {
		m, ok := result["result"].(map[string]interface{})
		if ok {
			return m, nil
		}
	}
	if e, ok := result["error"].(map[string]interface{}); ok {
		if msg, ok := e["message"].(string); ok {
			return nil, fmt.Errorf("%s", msg)
		}
	}
	return nil, fmt.Errorf("rpc error or empty result")
}

// envOr returns the environment variable, or def when it is unset or empty.
func envOr(name, def string) string {
	if v := os.Getenv(name); v != "" {
		return v
	}
	return def
}

// newServer builds the API. It is read-only apart from the faucet and contract
// verification, and must never accept private keys or seed phrases: wallets
// sign locally and submit the signed bytes to the node.
func newServer(corsOrigins string) *fiber.App {
	app := fiber.New(fiber.Config{
		DisableStartupMessage: true,
		BodyLimit:             1024 * 1024,
		ReadTimeout:           15 * time.Second,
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
		AllowOrigins: corsOrigins,
		AllowHeaders: "Origin, Content-Type, Accept",
	}))
	// Per client IP. The explorer polls several endpoints, hence the headroom.
	app.Use(rateLimit(300))

	registerRoutes(app)
	return app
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

func registerRoutes(app *fiber.App) {
	// /api/stats
	app.Get("/api/stats", func(c *fiber.Ctx) error {
		var wg sync.WaitGroup
		var hData, vData map[string]interface{}

		wg.Add(2)
		go func() {
			defer wg.Done()
			hData, _ = fetchRpc("thunder_blockNumber", nil)
		}()
		go func() {
			defer wg.Done()
			vData, _ = fetchRpc("thunder_getValidators", nil)
		}()
		wg.Wait()

		h := 0
		if hData != nil && hData["height"] != nil {
			h = int(hData["height"].(float64))
		}

		v := 0
		if vData != nil && vData["validators"] != nil {
			vals := vData["validators"].([]interface{})
			for _, val := range vals {
				vm := val.(map[string]interface{})
				if vm["is_active"] == true {
					v++
				}
			}
		}

		return c.JSON(fiber.Map{
			"blockHeight":      h,
			"activeValidators": v,
			"price":            1.24,
			"priceChange":      5.2,
			"totalStaked":      100000,
		})
	})

	// /api/blocks/latest
	app.Get("/api/blocks/latest", func(c *fiber.Ctx) error {
		hData, _ := fetchRpc("thunder_blockNumber", nil)
		currentHeight := 0
		if hData != nil && hData["height"] != nil {
			currentHeight = int(hData["height"].(float64))
		}

		limitStr := c.Query("limit", "10")
		maxBlocks, err := strconv.Atoi(limitStr)
		if err != nil {
			maxBlocks = 10
		}
		// Every block costs a call to the node.
		maxBlocks = min(max(maxBlocks, 1), 50)

		limit := currentHeight - maxBlocks
		if limit < 0 {
			limit = 0
		}

		var blocks []interface{}
		var transactions []interface{}

		for i := currentHeight; i >= limit; i-- {
			block, err := fetchRpc("thunder_getBlock", map[string]interface{}{"height": i})
			if err == nil && block != nil {
				if block["transactions"] == nil {
					block["transactions"] = []interface{}{}
				}
				blocks = append(blocks, block)
				txs := block["transactions"].([]interface{})
				transactions = append(transactions, txs...)
			}
		}

		if len(blocks) == 0 {
			blocks = append(blocks, fiber.Map{
				"height":       currentHeight,
				"hash":         "0x0000000000000000",
				"transactions": []interface{}{},
				"timestamp":    time.Now().Unix(),
				"validator":    "0x0000000000000000000000000000000000000000",
				"txn_count":    0,
			})
		}

		return c.JSON(fiber.Map{
			"blocks":       blocks,
			"transactions": transactions,
		})
	})

	// /api/block/:height
	app.Get("/api/block/:height", func(c *fiber.Ctx) error {
		heightStr := c.Params("height")
		h, err := strconv.Atoi(heightStr)
		if err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid height"})
		}

		block, _ := fetchRpc("thunder_getBlock", map[string]interface{}{"height": h})
		if block != nil {
			if block["transactions"] == nil {
				block["transactions"] = []interface{}{}
			}
			return c.JSON(block)
		}
		return c.Status(404).JSON(fiber.Map{"error": "Block not found"})
	})

	// /api/validators
	app.Get("/api/validators", func(c *fiber.Ctx) error {
		data, _ := fetchRpc("thunder_getValidators", nil)
		if data != nil && data["validators"] != nil {
			return c.JSON(data["validators"])
		}
		return c.JSON([]interface{}{})
	})

	// /api/mempool
	app.Get("/api/mempool", func(c *fiber.Ctx) error {
		data, _ := fetchRpc("thunder_getMempool", nil)
		if data != nil && data["mempool"] != nil {
			return c.JSON(data["mempool"])
		}
		return c.JSON([]interface{}{})
	})

	// /api/tx/:hash
	app.Get("/api/tx/:hash", func(c *fiber.Ctx) error {
		hash := c.Params("hash")
		tx, _ := fetchRpc("thunder_getTransactionByHash", map[string]interface{}{"hash": hash})
		if tx != nil {
			return c.JSON(tx)
		}
		return c.Status(404).JSON(fiber.Map{"error": "Transaction not found"})
	})

	// /api/account/:address
	app.Get("/api/account/:address", func(c *fiber.Ctx) error {
		address := c.Params("address")
		var balance int64 = 0

		accData, _ := fetchRpc("thunder_getAccount", map[string]interface{}{"address": address})
		if accData != nil && accData["balance"] != nil {
			// Thunder node returns numbers, but could be parsed as float64 by encoding/json
			switch v := accData["balance"].(type) {
			case float64:
				balance = int64(v)
			case string:
				parsed, _ := strconv.ParseInt(v, 10, 64)
				balance = parsed
			}
		}

		var isContract bool = false
		var codeLength int64 = 0
		if accData != nil {
			if v, ok := accData["is_contract"].(bool); ok {
				isContract = v
			}
			if cl, ok := accData["code_length"].(float64); ok {
				codeLength = int64(cl)
			}
		}

		transactions := []interface{}{}
		txData, _ := fetchRpc("thunder_getTransactionsByAddress", map[string]interface{}{"address": address})
		if txData != nil && txData["transactions"] != nil {
			transactions = txData["transactions"].([]interface{})
		}

		if balance == 0 && len(transactions) == 0 && !isContract {
			return c.Status(404).JSON(fiber.Map{"error": "Wallet not found or never used"})
		}

		return c.JSON(fiber.Map{
			"address":      address,
			"balance":      balance,
			"isContract":   isContract,
			"codeLength":   codeLength,
			"transactions": transactions,
		})
	})

	// /api/contract/verify
	app.Post("/api/contract/verify", rateLimit(10), func(c *fiber.Ctx) error {
		type VerifyReq struct {
			Address    string `json:"address"`
			SourceCode string `json:"sourceCode"`
		}
		var req VerifyReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}

		res, err := fetchRpc("thunder_verifyContract", map[string]interface{}{
			"address": req.Address,
			"source":  req.SourceCode,
		})

		if err != nil || res == nil {
			return c.Status(500).JSON(fiber.Map{"error": "Verification RPC failed"})
		}

		if verified, ok := res["verified"].(bool); ok && verified {
			// Save the source code to DB
			if db != nil {
				_, err = db.Exec(`
					INSERT INTO verified_contracts (address, source_code)
					VALUES ($1, $2)
					ON CONFLICT (address) DO UPDATE SET source_code = EXCLUDED.source_code
				`, req.Address, req.SourceCode)
				if err != nil {
					return c.Status(500).JSON(fiber.Map{"error": "Failed to save verified source code to DB"})
				}
			}
			return c.JSON(fiber.Map{"verified": true})
		}

		return c.Status(400).JSON(fiber.Map{"error": "Source code does not match deployed bytecode", "verified": false})
	})

	// /api/contract/source/:address
	app.Get("/api/contract/source/:address", func(c *fiber.Ctx) error {
		address := c.Params("address")
		var sourceCode string

		if db != nil {
			err := db.QueryRow("SELECT source_code FROM verified_contracts WHERE address = $1", address).Scan(&sourceCode)
			if err != nil {
				return c.Status(404).JSON(fiber.Map{"error": "Source code not found"})
			}
		} else {
			return c.Status(500).JSON(fiber.Map{"error": "Database not initialized"})
		}

		return c.JSON(fiber.Map{
			"address":    address,
			"sourceCode": sourceCode,
		})
	})

	// /api/faucet
	app.Post("/api/faucet", rateLimit(5), func(c *fiber.Ctx) error {
		type FaucetReq struct {
			Address string  `json:"address"`
			Amount  float64 `json:"amount"`
		}
		var req FaucetReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}

		// The node enforces the same cap and a per-address cooldown; checking
		// here too avoids float->uint64 overflow on absurd inputs.
		const maxFaucetTHDR = 1000.0
		if req.Amount <= 0 {
			req.Amount = maxFaucetTHDR // default
		}
		if req.Amount > maxFaucetTHDR {
			return c.Status(400).JSON(fiber.Map{"error": fmt.Sprintf("Faucet amount cannot exceed %.0f THDR", maxFaucetTHDR)})
		}
		nanoAmount := uint64(req.Amount * 1_000_000_000)

		res, err := fetchRpc("thunder_requestFaucet", map[string]interface{}{
			"address": req.Address,
			"amount":  nanoAmount,
		})

		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": err.Error()})
		}
		return c.JSON(res)
	})

}

func main() {
	// Load .env if exists
	_ = godotenv.Load("../../../.env") // run from this folder; .env is in the repository root

	// Initialize PostgreSQL
	dbUser := os.Getenv("DB_USER")
	if dbUser == "" {
		dbUser = "thunder"
	}
	dbPassword := os.Getenv("DB_PASSWORD")
	dbName := os.Getenv("DB_NAME")
	if dbName == "" {
		dbName = "thunder_db"
	}

	connStr := fmt.Sprintf("user=%s password=%s dbname=%s host=127.0.0.1 port=5432 sslmode=disable", dbUser, dbPassword, dbName)
	var err error
	db, err = sql.Open("postgres", connStr)
	if err != nil {
		fmt.Printf("❌ Failed to connect to PostgreSQL: %v\n", err)
	} else {
		// Wait for postgres to be ready (rudimentary check)
		for i := 0; i < 5; i++ {
			if err = db.Ping(); err == nil {
				break
			}
			time.Sleep(2 * time.Second)
		}

		if err == nil {
			_, err = db.Exec(`
				CREATE TABLE IF NOT EXISTS verified_contracts (
					address VARCHAR(66) PRIMARY KEY,
					source_code TEXT NOT NULL,
					verified_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
				);
				-- 0x + 64 hex characters; older tables were 2 too short.
				ALTER TABLE verified_contracts ALTER COLUMN address TYPE VARCHAR(66);
			`)
			if err != nil {
				fmt.Printf("❌ Failed to create table: %v\n", err)
			} else {
				fmt.Println("✅ PostgreSQL Database Initialized")
			}
		}
	}

	// Auto-verify system contracts on startup
	go func() {
		fmt.Println("⏳ Starting auto-verification routine in 3 seconds...")
		// Wait a bit for the RPC node to be ready
		time.Sleep(3 * time.Second)
		fmt.Println("⏳ Fetching System Contracts from RPC...")
		res, err := fetchRpc("thunder_getSystemInfo", map[string]interface{}{})
		if err != nil {
			fmt.Printf("❌ Auto-verify fetchRpc error: %v\n", err)
			return
		}
		if res == nil {
			fmt.Println("❌ Auto-verify fetchRpc returned nil response")
			return
		}

		systemContracts, ok := res["system_contracts"].(map[string]interface{})
		if !ok {
			fmt.Println("❌ Auto-verify system_contracts not found or invalid format")
			return
		}

		fmt.Printf("✅ Found %d system contracts. Verifying...\n", len(systemContracts))

		for name, addrObj := range systemContracts {
			addr, ok := addrObj.(string)
			if !ok {
				continue
			}
			// Dynamically search for the contract source in Core-Engine
			var sourcePath string
			rootDir := "../../../Core-Engine/contracts"
			filepath.Walk(rootDir, func(path string, info os.FileInfo, err error) error {
				if err == nil && !info.IsDir() && info.Name() == name+".ths" {
					sourcePath = path
				}
				return nil
			})

			if sourcePath != "" {
				sourceBytes, err := os.ReadFile(sourcePath)
				if err == nil {
					if db != nil {
						_, err = db.Exec(`
										INSERT INTO verified_contracts (address, source_code)
										VALUES ($1, $2)
										ON CONFLICT (address) DO UPDATE SET source_code = EXCLUDED.source_code
									`, addr, string(sourceBytes))
						if err == nil {
							fmt.Printf("✅ Automatically verified System Contract: %s at %s (Saved to DB)\n", name, addr)
						} else {
							fmt.Printf("❌ Failed to insert into DB: %v\n", err)
						}
					} else {
						fmt.Println("⚠️ DB not available, skipping save.")
					}
				} else {
					fmt.Printf("❌ Failed to read %s: %v\n", name, err)
				}
			} else {
				fmt.Printf("⚠️ Source for System Contract %s not found in %s\n", name, rootDir)
			}
		}
	}()

	app := newServer(envOr("THUNDER_CORS_ORIGINS", "http://localhost:5173,http://127.0.0.1:5173"))
	// Local only by default; put a TLS reverse proxy in front to publish it.
	addr := envOr("THUNDER_API_ADDR", "127.0.0.1:5050")
	fmt.Printf("🚀 Golang Fiber API Server listening on %s\n", addr)
	if err := app.Listen(addr); err != nil {
		fmt.Printf("Startup error: %v\n", err)
	}
}
