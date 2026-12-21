package main

import (
	"os"
	"path/filepath"
	"testing"
)

func TestResolveContractPathAllowsContracts(t *testing.T) {
	got, err := resolveContractPath("contracts/staking-pool/StakingPool.ths")
	if err != nil {
		t.Fatalf("expected StakingPool.ths to be allowed, got %v", err)
	}
	if filepath.Base(got) != "StakingPool.ths" {
		t.Fatalf("unexpected path %q", got)
	}
}

func TestResolveContractPathRejectsOutsideFiles(t *testing.T) {
	for _, p := range []string{
		"/etc/passwd",
		"../../.env",
		"../.env.ths",
		"contracts/../../Cargo.toml",
		"contracts/staking-pool/../../../README.md",
		"-h",
	} {
		if _, err := resolveContractPath(p); err == nil {
			t.Errorf("expected %q to be rejected", p)
		}
	}
}

func TestResolveContractPathRejectsSymlinkEscape(t *testing.T) {
	dir := filepath.Join(repoRoot, "Core-Engine", "contracts")
	link := filepath.Join(dir, "zz_test_escape.ths")
	target := filepath.Join(t.TempDir(), "secret.ths")
	if err := os.WriteFile(target, []byte("secret"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, link); err != nil {
		t.Skipf("cannot create symlink: %v", err)
	}
	defer os.Remove(link)

	if _, err := resolveContractPath("contracts/zz_test_escape.ths"); err == nil {
		t.Fatal("expected symlink pointing outside the contract roots to be rejected")
	}
}
