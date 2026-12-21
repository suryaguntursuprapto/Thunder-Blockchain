package main

import (
	"bytes"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/gofiber/fiber/v2"
	"github.com/gofiber/fiber/v2/middleware/cors"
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
		return nil, err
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

// repoRoot is where the CLI is run from (matches the cmd.Dir values below).
const repoRoot = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network"

// contractRoots are the only directories /api/tx/deploy may read from.
var contractRoots = []string{
	filepath.Join(repoRoot, "Core-Engine", "contracts"),
	filepath.Join(repoRoot, "examples"),
}

// resolveContractPath turns a client-supplied contract path into an absolute
// path inside contractRoots, so the deploy endpoint cannot be used to read
// arbitrary files on the server (e.g. "../../.env" or "/etc/passwd").
func resolveContractPath(file string) (string, error) {
	ext := strings.ToLower(filepath.Ext(file))
	if ext != ".ths" && ext != ".thunder" {
		return "", fmt.Errorf("contract file must end in .ths or .thunder")
	}
	candidate := file
	if !filepath.IsAbs(candidate) {
		candidate = filepath.Join(repoRoot, "Core-Engine", candidate)
	}
	resolved, err := filepath.EvalSymlinks(filepath.Clean(candidate))
	if err != nil {
		return "", fmt.Errorf("contract file not found")
	}
	for _, root := range contractRoots {
		realRoot, err := filepath.EvalSymlinks(root)
		if err != nil {
			continue
		}
		if strings.HasPrefix(resolved, realRoot+string(filepath.Separator)) {
			return resolved, nil
		}
	}
	return "", fmt.Errorf("contract file must be inside Core-Engine/contracts or examples")
}

func main() {
	// Load .env if exists
	_ = godotenv.Load("../../.env") // Since main.go runs in backend folder, .env is in root

	// Initialize PostgreSQL
	dbUser := os.Getenv("DB_USER")
	if dbUser == "" { dbUser = "thunder" }
	dbPassword := os.Getenv("DB_PASSWORD")
	dbName := os.Getenv("DB_NAME")
	if dbName == "" { dbName = "thunder_db" }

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
					address VARCHAR(64) PRIMARY KEY,
					source_code TEXT NOT NULL,
					verified_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
				);
			`)
			if err != nil {
				fmt.Printf("❌ Failed to create table: %v\n", err)
			} else {
				fmt.Println("✅ PostgreSQL Database Initialized")
			}
		}
	}

	app := fiber.New(fiber.Config{
		DisableStartupMessage: true,
	})

	app.Use(cors.New(cors.Config{
		AllowOrigins: "*",
		AllowHeaders: "Origin, Content-Type, Accept",
	}))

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

	// Serve the genesis file as an endpoint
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
	app.Post("/api/contract/verify", func(c *fiber.Ctx) error {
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

	// /api/tx/send
	app.Post("/api/tx/send", func(c *fiber.Ctx) error {
		type SendReq struct {
			To         string `json:"to"`
			Amount     string `json:"amount"`
			PrivateKey string `json:"private_key"`
		}
		var req SendReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}

		cmd := exec.Command("cargo", "run", "--bin", "thunder-cli", "--", "tx", "send", "--to="+req.To, "--amount="+req.Amount)
		cmd.Dir = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network"
		cmd.Stdin = bytes.NewBufferString(req.PrivateKey + "\n")
		
		output, err := cmd.CombinedOutput()
		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to execute tx send", "details": string(output)})
		}

		outStr := string(output)
		if strings.Contains(outStr, "❌") || strings.Contains(outStr, "Error") || strings.Contains(outStr, "error") {
			return c.Status(400).JSON(fiber.Map{"error": outStr})
		}

		return c.JSON(fiber.Map{
			"success": true,
			"output":  outStr,
		})
	})

	// /api/tx/stake
	app.Post("/api/tx/stake", func(c *fiber.Ctx) error {
		type StakeReq struct {
			Amount     string `json:"amount"`
			Duration   int    `json:"duration"`
			PrivateKey string `json:"private_key"`
		}
		var req StakeReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}
		
		pkHex := req.PrivateKey
		pkHex = strings.TrimPrefix(pkHex, "0x")

		seed, err := hex.DecodeString(pkHex)
		if err != nil || len(seed) != 32 {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid private key format"})
		}
		
		cmd := exec.Command("cargo", "run", "--bin", "thunder-cli", "--", "tx", "stake", "--amount="+req.Amount, "--duration="+strconv.Itoa(req.Duration))
		cmd.Dir = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network"
		cmd.Stdin = bytes.NewBufferString(pkHex + "\n")
		
		output, err := cmd.CombinedOutput()
		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to execute tx stake", "details": string(output)})
		}

		outStr := string(output)
		if strings.Contains(outStr, "❌") || strings.Contains(outStr, "Error") || strings.Contains(outStr, "error") {
			return c.Status(400).JSON(fiber.Map{"error": outStr})
		}

		return c.JSON(fiber.Map{
			"success": true,
			"output":  outStr,
		})
	})

	// /api/tx/unstake
	app.Post("/api/tx/unstake", func(c *fiber.Ctx) error {
		type UnstakeReq struct {
			PrivateKey string `json:"private_key"`
		}
		var req UnstakeReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}
		
		pkHex := req.PrivateKey
		pkHex = strings.TrimPrefix(pkHex, "0x")

		seed, err := hex.DecodeString(pkHex)
		if err != nil || len(seed) != 32 {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid private key format"})
		}
		
		cmd := exec.Command("cargo", "run", "--bin", "thunder-cli", "--", "tx", "unstake")
		cmd.Dir = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network"
		cmd.Stdin = bytes.NewBufferString(pkHex + "\n")
		
		output, err := cmd.CombinedOutput()
		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to execute tx unstake", "details": string(output)})
		}

		outStr := string(output)
		if strings.Contains(outStr, "❌") || strings.Contains(outStr, "Error") || strings.Contains(outStr, "error") {
			return c.Status(400).JSON(fiber.Map{"error": outStr})
		}

		return c.JSON(fiber.Map{
			"success": true,
			"output":  outStr,
		})
	})

	// /api/tx/deploy
	app.Post("/api/tx/deploy", func(c *fiber.Ctx) error {
		type DeployReq struct {
			PrivateKey string `json:"private_key"`
			File       string `json:"file"`
		}
		var req DeployReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}
		
		pkHex := req.PrivateKey
		pkHex = strings.TrimPrefix(pkHex, "0x")

		contractPath, err := resolveContractPath(req.File)
		if err != nil {
			return c.Status(400).JSON(fiber.Map{"error": err.Error()})
		}

		cmd := exec.Command("cargo", "run", "--bin", "thunder-cli", "--", "tx", "deploy", "--file="+contractPath)
		cmd.Dir = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network/Core-Engine"
		cmd.Stdin = bytes.NewBufferString(pkHex + "\n")
		
		output, err := cmd.CombinedOutput()
		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to execute tx deploy", "details": string(output)})
		}

		outStr := string(output)
		if strings.Contains(outStr, "❌") || strings.Contains(outStr, "Error") || strings.Contains(outStr, "error") {
			return c.Status(400).JSON(fiber.Map{"error": outStr})
		}

		return c.JSON(fiber.Map{
			"success": true,
			"output":  outStr,
		})
	})

	// /api/tx/call
	app.Post("/api/tx/call", func(c *fiber.Ctx) error {
		type CallReq struct {
			PrivateKey string `json:"private_key"`
			To         string `json:"to"`
			Function   string `json:"function"`
			Amount     string `json:"amount"`
		}
		var req CallReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}
		
		pkHex := req.PrivateKey
		pkHex = strings.TrimPrefix(pkHex, "0x")

		amt := req.Amount
		if amt == "" {
			amt = "0"
		}

		cmd := exec.Command("cargo", "run", "--bin", "thunder-cli", "--", "tx", "call", "--to="+req.To, "--function="+req.Function, "--amount="+amt)
		cmd.Dir = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network/Core-Engine"
		cmd.Stdin = bytes.NewBufferString(pkHex + "\n")
		
		output, err := cmd.CombinedOutput()
		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to execute tx call", "details": string(output)})
		}

		outStr := string(output)
		if strings.Contains(outStr, "❌") || strings.Contains(outStr, "Error") || strings.Contains(outStr, "error") {
			return c.Status(400).JSON(fiber.Map{"error": outStr})
		}

		return c.JSON(fiber.Map{
			"success": true,
			"output":  outStr,
		})
	})

	// /api/faucet
	app.Post("/api/faucet", func(c *fiber.Ctx) error {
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

	// /api/wallet/derive-address
	app.Post("/api/wallet/derive-address", func(c *fiber.Ctx) error {
		type DeriveReq struct {
			Seed  string `json:"seed"`
			Index int    `json:"index"`
		}
		var req DeriveReq
		if err := c.BodyParser(&req); err != nil {
			return c.Status(400).JSON(fiber.Map{"error": "Invalid request body"})
		}
		
		cmd := exec.Command("cargo", "run", "--bin", "thunder-cli", "--", "wallet", "derive-address", "--seed="+req.Seed, "--index="+strconv.Itoa(req.Index))
		cmd.Dir = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network"
		
		output, err := cmd.CombinedOutput()
		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to derive address", "details": string(output)})
		}
		
		outStr := strings.TrimSpace(string(output))
		lines := strings.Split(outStr, "\n")
		var jsonLine string
		for _, line := range lines {
			if strings.HasPrefix(strings.TrimSpace(line), "{") {
				jsonLine = line
				break
			}
		}
		
		var result map[string]interface{}
		if err := json.Unmarshal([]byte(jsonLine), &result); err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to parse derive output", "details": outStr})
		}
		
		return c.JSON(result)
	})

	// /api/wallet/generate-seed
	app.Post("/api/wallet/generate-seed", func(c *fiber.Ctx) error {
		cmd := exec.Command("cargo", "run", "--bin", "thunder-cli", "--", "wallet", "generate-seed")
		cmd.Dir = "/Applications/XAMPP/xamppfiles/htdocs/Thunder-Network"
		
		output, err := cmd.CombinedOutput()
		if err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to generate seed", "details": string(output)})
		}
		
		outStr := strings.TrimSpace(string(output))
		// find the json output
		lines := strings.Split(outStr, "\n")
		var jsonLine string
		for _, line := range lines {
			if strings.HasPrefix(strings.TrimSpace(line), "{") {
				jsonLine = line
				break
			}
		}
		
		var result map[string]interface{}
		if err := json.Unmarshal([]byte(jsonLine), &result); err != nil {
			return c.Status(500).JSON(fiber.Map{"error": "Failed to parse seed output", "details": outStr})
		}
		
		return c.JSON(result)
	})

	fmt.Println("🚀 Golang Fiber API Server listening on port 5050")
	if err := app.Listen(":5050"); err != nil {
		fmt.Printf("Startup error: %v\n", err)
	}
}
