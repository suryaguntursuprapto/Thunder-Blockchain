package main

import (
	"database/sql"
	"errors"
	"fmt"
	"log"
	"net"
	"net/url"
	"sync"
	"time"

	_ "github.com/lib/pq"
)

// errNoSource means no verified source is stored for an address.
var errNoSource = errors.New("source code not found")

// sourceStore keeps contract sources the node has verified.
type sourceStore interface {
	save(address, source string) error
	load(address string) (string, error)
}

type pgStore struct{ db *sql.DB }

func (s pgStore) save(address, source string) error {
	_, err := s.db.Exec(`
		INSERT INTO verified_contracts (address, source_code)
		VALUES ($1, $2)
		ON CONFLICT (address) DO UPDATE SET source_code = EXCLUDED.source_code, verified_at = CURRENT_TIMESTAMP
	`, address, source)
	return err
}

func (s pgStore) load(address string) (string, error) {
	var source string
	err := s.db.QueryRow("SELECT source_code FROM verified_contracts WHERE address = $1", address).Scan(&source)
	if errors.Is(err, sql.ErrNoRows) {
		return "", errNoSource
	}
	return source, err
}

// memStore is used when there is no database, and by tests. Verified sources
// then last until the server stops.
type memStore struct {
	mu      sync.Mutex
	sources map[string]string
}

func newMemStore() *memStore { return &memStore{sources: map[string]string{}} }

func (s *memStore) save(address, source string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.sources[address] = source
	return nil
}

func (s *memStore) load(address string) (string, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	source, ok := s.sources[address]
	if !ok {
		return "", errNoSource
	}
	return source, nil
}

type dbConfig struct {
	user, password, name, host, port, sslMode string
}

// connString builds a URL, so a password with spaces or quotes stays intact.
// Connections leave the host encrypted unless the database is on it.
func (c dbConfig) connString() string {
	mode := c.sslMode
	if mode == "" {
		mode = "require"
		if c.host == "localhost" || net.ParseIP(c.host).IsLoopback() {
			mode = "disable"
		}
	}
	u := url.URL{
		Scheme:   "postgres",
		User:     url.UserPassword(c.user, c.password),
		Host:     net.JoinHostPort(c.host, c.port),
		Path:     "/" + c.name,
		RawQuery: url.Values{"sslmode": {mode}}.Encode(),
	}
	return u.String()
}

// openStore connects to PostgreSQL, or falls back to memory when it cannot.
func openStore(c dbConfig) (sourceStore, func()) {
	db, err := sql.Open("postgres", c.connString())
	if err == nil {
		for i := 0; i < 5; i++ {
			if err = db.Ping(); err == nil {
				break
			}
			time.Sleep(2 * time.Second)
		}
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
			-- Addresses are looked up in lower case.
			UPDATE verified_contracts SET address = lower(address) WHERE address <> lower(address)
				AND NOT EXISTS (SELECT 1 FROM verified_contracts v WHERE v.address = lower(verified_contracts.address));
		`)
	}
	if err != nil {
		log.Printf("PostgreSQL unavailable (%v): verified sources are kept in memory only", err)
		if db != nil {
			db.Close()
		}
		return newMemStore(), func() {}
	}
	log.Println("PostgreSQL ready")
	return pgStore{db}, func() { db.Close() }
}

func (c dbConfig) String() string {
	return fmt.Sprintf("%s@%s:%s/%s", c.user, c.host, c.port, c.name)
}
