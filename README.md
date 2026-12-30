<p align="center">
  <img src="assets/banner.png" width="100%" alt="Thunder Blockchain Logo Horizontal">
</p>

# 🚀 Thunder Blockchain - High-Performance Decentralized Network
![License: BSL 1.1](https://img.shields.io/badge/License-BSL%201.1-blue.svg) ![Rust](https://img.shields.io/badge/Rust-Production-orange.svg)

## 🌟 Overview

Thunder is a high-performance, modular blockchain network built entirely in Rust. It is designed for maximum throughput, leveraging a DAG-based **Virtual Voting (aBFT)** consensus algorithm (Hashgraph-inspired), and features a custom virtual machine (**ThunderVM**) powered by its own deeply-integrated language (**ThunderScript**).

## 📜 Licensing & Architecture Structure

This project uses dual licensing and is being structured into the following modular components for future scalability:

### 🔐 Blockchain Infrastructure (BSL 1.1)

**Components (Future Architecture):**
- `Core-Engine/` - Consensus (aBFT), mempool, state management, sharding
- `development/` - Node implementation, integration, contracts, ThunderVM
- `audit/` - Security audit tools and compliance tests
- `governance/` - DAO and governance mechanisms
- `deployment/` - Node deployment and orchestration
- `infrastructure/` - RPC API, node infrastructure, backend services
- `testing/` - Integration tests, testnet tools
- `monitoring/` - Production monitoring and metrics

**License:** Business Source License 1.1 - Perpetual Proprietary
**Usage:**
- ✅ Non-production use (testing, development, evaluation) - FREE
- ⚠️ Production use requires commercial license
- 🔒 Proprietary license - remains under BSL 1.1 indefinitely

### 📱 Client Applications (Apache-2.0)

**Components:**
- `applications/thunder-mobile/` - Mobile wallet
- `applications/thunder-wallet/` - Browser extension wallet
- `applications/thunderscan/` - Blockchain explorer
- `applications/thunder-cli/` - Command-line tools (currently in `Core-Engine`)

**License:** Apache License 2.0
**Usage:** Fully open-source - use, modify, distribute freely

---

## 🚀 CORE FEATURES (v2.3.0)

### ⚡ ThunderVM & ThunderScript
- **Stack-based VM**: Extremely lightweight execution environment.
- **256-bit words**: every value (stack, locals, storage, hashes, addresses) is an
  unsigned 256-bit word. `+`, `-` and `*` fail the call on overflow instead of
  wrapping; `addmod(a, b, n)` and `mulmod(a, b, n)` compute with the full 512-bit
  intermediate. Contracts see full 32-byte addresses, and hashes keep all 256 bits.
  ThunderScript takes literals up to 2²⁵⁶−1, in decimal or hex (`0xFF_FF`); `u256`
  and `u64` both name the 256-bit word. Coin amounts on the chain stay 64-bit nano-THDR.
- **Micro-Gas Metering**: Every single opcode executed consumes precise gas to prevent infinite loops and bounded computation.
- **Custom Compiler**: The `thunder-lang` crate contains a full Lexer, Parser, AST Generator, and Compiler that translates ThunderScript directly to Bytecode.

### 🏛️ Directed Acyclic Graph (DAG) aBFT Consensus
- **Virtual Voting**: Nodes do not need to send voting messages across the network. By gossiping "Events" containing 2 hashes (Self-Parent & Other-Parent), every node can mathematically calculate what everyone else would vote for.
- **Leaderless ordering**: Every validator creates events; each node derives the same blocks from them.
- **Finality**: A block is final once validators holding more than 2/3 of the stake have signed it. This is safe while less than 1/3 of the stake is dishonest. If 1/3 or more is offline, the chain stops until it returns; it does not split.

### 🔐 Cryptography & Storage
- **Hybrid signatures**: Ed25519 together with ML-DSA-65; both must be valid.
- **State roots**: Each block commits to the entire state with an incremental lattice hash (LtHash over SHAKE256).
- **RocksDB State**: High-performance multithreaded raw block and world-state persistent storage (`rust-rocksdb`) built natively via C++ bindings for blazing fast disk I/O.

### 🌐 Peer-to-Peer Network
- **Encrypted links**: Every connection starts with a hybrid (classical + post-quantum) handshake in which both sides prove their node key. Nodes of a different network are refused.
- **Event gossip**: Nodes send each other the consensus events the other side lacks; blocks and their certificates are synced the same way.
- **Peer discovery**: A node starts from the addresses passed with `--bootnode` and learns more from its peers. It only passes on addresses it has connected to itself, keeps at most 8 addresses and 2 incoming connections per IP address, and gives validators of the current committee priority, so one machine cannot surround it with its own nodes. Bootnodes are always redialed.

---

## 🏆 ACHIEVED ROADMAP SUMMARY (v2.3.X)

- **✅ Phase 1: Core Foundation**
  Implementation of the DAG-based aBFT Consensus, ThunderScript Compiler, and Virtual Machine ecosystem.
  
- **✅ Phase 2: High Performance Engine**
  Implementation of multithreading state querying and the transition to high-throughput RocksDB caching architectures.
  
- **🚧 Phase 3: Cross-Chain Validation**
  VM-level cryptography for bridging is in place (`VerifySig`, `Keccak256`, `MStore`). The Ethereum bridge itself is **not implemented**: `thunder-relayer` is a skeleton that refuses to start, and the node has no mint endpoint for bridged assets.
  
- **✅ Phase 4: Decentralized Testnet deployment**
  Production-grade 3-Node distributed matrix execution powered locally by native Docker Compose isolated topologies.

- **✅ Phase 5: Ecosystem Tooling**
  `ThunderScan` block explorer, the browser wallet extension and the JS/TS SDK.

- **✅ Phase 6: Post-Quantum Cryptography**
  Every transaction is signed with both Ed25519 and ML-DSA-65 (FIPS 204, CRYSTALS-Dilithium); a forged signature of either kind is refused.

- **✅ Phase 6.5: Validator Security (v2.3.0)**
  Slashing of equivocating validators, genesis v2 (the file sets the network's rules), unbonding, encrypted node keystores, and `/health` and `/metrics` endpoints.

## ⚠️ UPCOMING UPGRADES


- **Phase 7: Extreme Scalability Architecture**
  Overhauling ThunderVM for **Object-Centric Parallel Execution** capable of scaling up to 400.000+ TPS via Dynamic State Sharding & ZK-Stateless architecture.

## 🛠️ QUICK START

### Prerequisites
- **Rust**: 1.101, pinned in `rust-toolchain.toml` (rustup installs it)
- **OS**: Linux, macOS, or WSL2

### Building the Project
```bash
git clone https://github.com/suryaguntursuprapto/Thunder-Blockchain.git
cd Thunder-Blockchain
cargo build --release
```

### Running the Node
```bash
# 1. Create a node key once, encrypted with a password (asked for twice)
mkdir -p secrets
cargo run -p thunder-cli -- node keystore --out secrets/node.keystore

# 2. Start a node with the CLI (JSON-RPC binds to 127.0.0.1:8080 by default)
cargo run -p thunder-cli -- node start --port 9000 --keystore secrets/node.keystore
```

The keystore is encrypted with scrypt (128 MiB) and XChaCha20-Poly1305 and only its
owner can read the file; the password is asked for at start, or read from
`--password-file` or `THUNDER_KEYSTORE_PASSWORD` for unattended starts. An existing
plain key can be encrypted with `node keystore --secret-file <file> --out <keystore>`.
`--secret-file` still works, but warns that the key is not encrypted. `tx` and
`wallet` take `--keystore` too.

Without `--genesis` the node starts a network of its own, with itself as the only
validator. Its genesis is written to `<data-dir>/genesis.json` on the first start and
read from there afterwards.

### Running a Network of Several Nodes
All nodes must use the same genesis file. It lists the first validators by public
key (printed by `wallet create`); nobody has to share a secret key. It also holds the
network's rules and the compiled system contracts, so every node, whatever version
built it, derives the same block 0.

```bash
# 1. Once, on any machine; then copy genesis.json to every node
thunder-cli node genesis --chain-id 4242 --out genesis.json \
  --validator <public-key-1> --validator <public-key-2> \
  --validator <public-key-3> --validator <public-key-4>
#    It prints the network id (the hash of block 0). Publish it with the file.

# 2. On every node, listing the addresses of some others
thunder-cli node start --genesis genesis.json --genesis-hash <network-id> \
  --secret-file secrets/node_secret --p2p-host 0.0.0.0 --port 9000 \
  --bootnode 203.0.113.10:9000
```

- **Chain id:** a transaction signed for one network is valid on every network with
  the same chain id, so give each network its own. 100 is the Thunder testnet, the
  chain the browser wallet signs for.
- **Rules** (`params` in the file, flags of `node genesis`): `--min-stake` (THDR,
  default 1000), `--epoch-rounds` (default 200), `--block-subsidy` (THDR per block,
  default 0.01; half goes to a validator picked by stake, half is burned with half the
  fees), `--slash-percent` (default 10) and `--unbonding-epochs` (default 2, at least
  2). `--validator-stake` and
  `--validator-balance` set what each validator starts with (default: 200,000,000 THDR
  staked and 1,000,000,000 spendable, split equally); `--account ADDRESS=THDR` funds
  any other account, such as a treasury or a faucet. Every node checks the file before
  it starts.
- `--genesis-hash` makes a node refuse a genesis file that is not the network's,
  before it writes anything. Nodes of other networks cannot connect either: the P2P
  handshake is signed over the network id.
- Use at least 4 validators with equal stake: that is the smallest network that
  keeps running when one of them fails.
- P2P listens on `127.0.0.1` unless `--p2p-host` says otherwise.
- A node whose key is not a validator follows the chain. It becomes a validator by
  staking at least the minimum stake with that key, which takes effect in the next
  epoch:
  `thunder-cli tx --rpc-url http://127.0.0.1:8080 --chain-id 4242 --keystore secrets/node.keystore stake --amount 1000`.
  While a stake, an unstake or an unbonding waits for an epoch to end, validators keep
  the rounds going even when there are no transactions; otherwise an idle network
  rests.
- **Unstaking** (`tx unstake`) withdraws all of the stake, genesis stake included, and
  the validator leaves the committee at the next epoch. The coins are paid out (as a
  `StakeRelease` transaction) at the end of the `--unbonding-epochs`-th epoch after the
  unstake (default 2); until then they can still be slashed, so a validator cannot
  escape punishment by unstaking. The last validator cannot unstake.
- Never run two nodes with the same key: they sign conflicting events. That is
  punished like an attack: the slash percent of the validator's stake, unbonding coins
  included, is burned and its address can never be a validator again. The rest of its
  stake can still be unstaked.
- Data directories and genesis files of older versions are refused. They are not
  deleted; create a new genesis file and pass a new `--data-dir`. Genesis files
  name the VM their contracts are compiled for (`"vm": 2`, the 256-bit VM); files of
  the 64-bit VM (v2.3.0 and earlier) are refused.

To run such a network on VPS hosts, as hardened systemd services with an HTTPS
RPC, firewall, backups and alerts, follow [deploy/README.md](deploy/README.md).

### Sending Transactions with the CLI
`wallet`, `tx` and `contract` talk to the node at `--rpc-url` (or `THUNDER_RPC_URL`;
default `http://127.0.0.1:8080`). They sign for the chain id that node reports; pass
`--chain-id` (or `THUNDER_CHAIN_ID`) whenever the node is not your own, and the CLI
refuses to sign if the node is on another chain. The gas price is the node's
suggestion unless `--gas-price` is given.

### Checking a Running Node
```bash
thunder-cli node status            # height, epoch, peers, mempool, role
thunder-cli tx send --to <address> --amount 2.5   # amounts in THDR; asks for the key
curl http://127.0.0.1:8080/health  # 200 while the node works, 503 once it cannot
curl http://127.0.0.1:8080/metrics # Prometheus: height, epoch, peers, mempool, …
```
A request that hits an internal error gets JSON-RPC error -32603 instead of a dropped
connection, and is counted in `thunder_rpc_internal_errors_total`.

### Tests and Fuzzing
The Rust version is pinned in `rust-toolchain.toml` (rustup installs it), so local
builds and CI see the same lints. CI also runs the Go, website and wallet checks on
every push.
```bash
cargo test --workspace   # includes a crash test that kills the node with SIGKILL
# The fuzz tests run a short session by default. For a longer one:
THUNDER_FUZZ_ITERS=20000 cargo test -p thunder-network fuzz
# A failure prints the seed that replays it:
THUNDER_FUZZ_SEED=<seed> THUNDER_FUZZ_ITERS=1 cargo test -p thunder-network fuzz
```
Throughput on this machine (signature checks, execution, one validator, and four
validators in one process; about 45 s for 10,000 transfers):
```bash
cargo run --release -p thunder-network --example tps -- --txs 10000
```
The fuzz tests cover damaged and forged P2P messages fed to a node, random and damaged contracts
deployed and called through the state machine, random VM programs, and mutated
ThunderScript sources. They run on stable Rust; no `cargo-fuzz` is needed.

### Running ThunderScan
The explorer is a Go API (`applications/website/backend`) in front of one node, and a
React app (`applications/website/frontend`).
```bash
cd applications/website/backend && go run .          # API on 127.0.0.1:5050
cd applications/website/frontend && npm run dev       # explorer on localhost:5173
```
The API caches what it asks the node, so visitors do not multiply the node's load.
It reads `THUNDER_RPC_URL`, `THUNDER_API_ADDR`, `THUNDER_CORS_ORIGINS`,
`THUNDER_TRUSTED_PROXIES` (reverse proxies whose `X-Forwarded-For` it believes, for
per-visitor rate limits) and `DB_HOST`/`DB_PORT`/`DB_SSLMODE` besides the `DB_*`
credentials; see `.env.example`. Without PostgreSQL it keeps verified sources in
memory. Build the frontend with `VITE_THUNDERSCAN_API=https://your-api` to publish it.
Every view has its own URL, so links can be shared: `/thunderscan/testnet/block/<height>`,
`/tx/<hash>`, `/address/<address>`, `/blocks?before=<height>`, `/txs`, `/validators` and
`/developers` (older `?tx=<hash>` links still work).

---

## 📚 API REFERENCE (JSON-RPC 2.0)

Nodes expose a JSON-RPC endpoint at `http://127.0.0.1:8080`. It only listens on
localhost unless you pass `--rpc-host 0.0.0.0`; do that only behind a firewall or
reverse proxy.

- **Contract results:** `thunder_call` returns `return_value` as a decimal string
  (a 256-bit word) and `return_hex` as its 32 bytes in hex.
- **Browsers:** web pages cannot call the RPC unless you allow their origin with
  `--rpc-cors-origin https://your.site` (repeatable; `*` allows every site). The
  browser wallet extension is not affected.
- **Faucet:** `thunder_requestFaucet` pays from the node's own balance, so it is off
  unless the node is started with `--faucet`. A request may ask for any amount up to
  `--faucet-max` (THDR, default 1000), once per `--faucet-cooldown` minutes per address
  (default 60; 0 for no wait). `thunder_faucetInfo` tells a page those limits.
- **Staking:** `thunder_getValidators` lists the stakers, the slashed addresses and the
  `unbonding` coins with the epoch each is paid out in.
- **Amounts** (`value`, `stake`, `balance`, `fee`, `reward`) are decimal strings of
  nano-THDR (10⁻⁹ THDR): they can exceed what a JavaScript number holds exactly.
- **Outcomes:** transactions carry `status` (`success`, `failed`, `pending`, or
  `unknown` for ones finalised before nodes recorded outcomes), `gas_used`, `fee`
  and `error`. Outcomes are kept by each node; blocks do not commit to them.

**Check Balance:**
```json
{
  "jsonrpc": "2.0",
  "method": "thunder_getBalance",
  "params": { "address": "<address>" },
  "id": 1
}
```

**Send Transaction:** transactions are signed on the client with both key types; use
the SDK in `Core-Engine/thunder-sdk` to build and submit them.

---

⚠️ **Disclaimer:** Thunder Blockchain is experimental software currently in the Testnet phase. Use at your own risk. Always test thoroughly before securing real assets.
