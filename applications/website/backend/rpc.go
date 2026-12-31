package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"sync"
	"time"
)

// errNodeUnavailable means the node could not be reached or answered with
// something that is not JSON-RPC. Handlers turn it into 503.
var errNodeUnavailable = errors.New("the node is unavailable")

// rpcError is an error the node returned, such as "block not found".
type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

func (e *rpcError) Error() string { return e.Message }

// maxRpcResponse bounds what is read from the node. A block is at most 8 MiB
// encoded; its JSON is larger.
const maxRpcResponse = 64 << 20

type rpcClient struct {
	url  string
	http *http.Client
}

func newRpcClient(url string) *rpcClient {
	return &rpcClient{url: url, http: &http.Client{Timeout: 5 * time.Second}}
}

// call returns the raw "result" so numbers and strings reach the browser as
// the node wrote them.
func (r *rpcClient) call(method string, params any) (json.RawMessage, error) {
	return r.callFor("", method, params)
}

// callFor is call on behalf of the visitor at clientIP, which the node reads
// from X-Forwarded-For (it trusts that header from loopback, and from the
// proxies it is told to) to apply its limits per client, such as the
// faucet's. Empty: the API's own call.
func (r *rpcClient) callFor(clientIP, method string, params any) (json.RawMessage, error) {
	if params == nil {
		params = map[string]any{}
	}
	body, err := json.Marshal(map[string]any{"jsonrpc": "2.0", "method": method, "params": params, "id": 1})
	if err != nil {
		return nil, err
	}
	req, err := http.NewRequest(http.MethodPost, r.url, bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	if clientIP != "" {
		req.Header.Set("X-Forwarded-For", clientIP)
	}
	resp, err := r.http.Do(req)
	if err != nil {
		log.Printf("rpc %s: %v", method, err) // keep internals out of responses
		return nil, errNodeUnavailable
	}
	defer resp.Body.Close()
	raw, err := io.ReadAll(io.LimitReader(resp.Body, maxRpcResponse))
	if err != nil {
		log.Printf("rpc %s: %v", method, err)
		return nil, errNodeUnavailable
	}
	var envelope struct {
		Result json.RawMessage `json:"result"`
		Error  *rpcError       `json:"error"`
	}
	if err := json.Unmarshal(raw, &envelope); err != nil {
		log.Printf("rpc %s: invalid response: %v", method, err)
		return nil, errNodeUnavailable
	}
	if envelope.Error != nil {
		return nil, envelope.Error
	}
	if len(envelope.Result) == 0 {
		return nil, errNodeUnavailable
	}
	return envelope.Result, nil
}

// callInto decodes the result into out.
func (r *rpcClient) callInto(method string, params any, out any) error {
	raw, err := r.call(method, params)
	if err != nil {
		return err
	}
	if err := json.Unmarshal(raw, out); err != nil {
		return fmt.Errorf("%s: unexpected result: %w", method, err)
	}
	return nil
}

// memo keeps one result for ttl. Callers that arrive while it is being
// fetched wait for that fetch instead of starting their own, so the number
// of visitors does not multiply the load on the node.
type memo struct {
	ttl time.Duration
	mu  sync.Mutex
	at  time.Time
	val json.RawMessage
	err error
}

func (m *memo) get(fetch func() (json.RawMessage, error)) (json.RawMessage, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if !m.at.IsZero() && time.Since(m.at) < m.ttl {
		return m.val, m.err
	}
	m.val, m.err = fetch()
	m.at = time.Now()
	return m.val, m.err
}

// blockCache holds blocks below the tip. Those are final, so they never
// change and need no expiry, as long as the node stays on the same network:
// heights are only meaningful within one network.
type blockCache struct {
	mu      sync.Mutex
	max     int
	network string
	blocks  map[uint64]json.RawMessage
}

// useNetwork records the network the node serves. When it differs from the
// one the cached blocks came from, they are dropped; it reports whether so.
func (c *blockCache) useNetwork(id string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	if id == c.network {
		return false
	}
	changed := c.network != "" || len(c.blocks) > 0
	c.network = id
	clear(c.blocks)
	return changed
}

func newBlockCache(max int) *blockCache {
	return &blockCache{max: max, blocks: make(map[uint64]json.RawMessage)}
}

func (c *blockCache) get(height uint64) (json.RawMessage, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	b, ok := c.blocks[height]
	return b, ok
}

func (c *blockCache) put(height uint64, block json.RawMessage) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if len(c.blocks) >= c.max {
		// Drop the oldest: visitors mostly look at recent blocks.
		oldest := height
		for h := range c.blocks {
			if h < oldest {
				oldest = h
			}
		}
		if oldest == height {
			return
		}
		delete(c.blocks, oldest)
	}
	c.blocks[height] = block
}
