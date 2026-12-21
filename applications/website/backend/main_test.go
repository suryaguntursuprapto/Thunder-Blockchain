package main

import (
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/gofiber/fiber/v2"
)

const testOrigin = "http://localhost:5173"

func status(t *testing.T, app *fiber.App, method, path, body string) int {
	t.Helper()
	req := httptest.NewRequest(method, path, strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	res, err := app.Test(req, -1)
	if err != nil {
		t.Fatal(err)
	}
	return res.StatusCode
}

// Keys must stay in the wallet: these endpoints used to receive them.
func TestKeyTakingEndpointsAreGone(t *testing.T) {
	app := newServer(testOrigin)
	for _, path := range []string{
		"/api/tx/send", "/api/tx/stake", "/api/tx/unstake", "/api/tx/deploy", "/api/tx/call",
		"/api/wallet/derive-address", "/api/wallet/generate-seed",
	} {
		if got := status(t, app, "POST", path, "{}"); got != 404 && got != 405 {
			t.Errorf("POST %s = %d, want 404 or 405", path, got)
		}
	}
}

func TestCorsOnlyAllowsConfiguredOrigins(t *testing.T) {
	app := newServer(testOrigin)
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

func TestFaucetIsRateLimited(t *testing.T) {
	app := newServer(testOrigin)
	// Over the cap, so the request is refused before it reaches a node.
	const body = `{"address":"0x00","amount":5000}`
	for i := 0; i < 5; i++ {
		if got := status(t, app, "POST", "/api/faucet", body); got != 400 {
			t.Fatalf("request %d = %d, want 400", i, got)
		}
	}
	if got := status(t, app, "POST", "/api/faucet", body); got != 429 {
		t.Fatalf("sixth request = %d, want 429", got)
	}
}

func TestPanicsDoNotLeakOrKillTheServer(t *testing.T) {
	app := newServer(testOrigin)
	app.Get("/panic", func(*fiber.Ctx) error { panic("secret detail") })
	res, err := app.Test(httptest.NewRequest("GET", "/panic", nil), -1)
	if err != nil {
		t.Fatal(err)
	}
	body := make([]byte, 200)
	n, _ := res.Body.Read(body)
	if res.StatusCode != 500 || strings.Contains(string(body[:n]), "secret") {
		t.Fatalf("got %d %s", res.StatusCode, body[:n])
	}
}
