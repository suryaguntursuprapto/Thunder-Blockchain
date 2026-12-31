# Deploying Thunder Network on VPS hosts

A testnet of four validators, each on its own VPS, plus an optional fifth
host that serves the public JSON-RPC (wallet, explorer, faucet) over HTTPS.
For a network that stays up through upgrades and a failure, see
[Zero-downtime layout](#zero-downtime-layout): seven validators and two RPC
hosts.
The node runs as a hardened systemd service; nothing here needs Docker.

| File | Installed as | Purpose |
| --- | --- | --- |
| `install.sh` | — | Installs the binary, user, units, journald limit, backup script |
| `systemd/thunder-node.service` | `/etc/systemd/system/` | The node, sandboxed; keystore passed as a systemd credential |
| `thunder-node.env.example` | `/etc/thunder/node.env` | Network id, ports, bootnodes, extra flags |
| `firewall.sh` | — | ufw: SSH (rate limited), P2P, and 80/443 on the RPC host only |
| `nginx/thunder-rpc.conf` | `/etc/nginx/sites-available/thunder-rpc` | Public RPC with TLS and per-client rate limits |
| `backup.sh`, `systemd/thunder-backup.*` | `/usr/local/sbin/thunder-backup`, timer | Daily archive of the chain data |
| `journald-thunder.conf` | `/etc/systemd/journald.conf.d/thunder.conf` | Caps the logs at 1 GB / 30 days |
| `monitoring/` | `/etc/prometheus/` | Scrape config and alert rules |

## Rules that keep a validator safe

- **Never run one keystore on two machines**, not even for a minute while
  moving hosts. Both would sign events for the same validator; that is
  equivocation, punished by burning `slash_percent` of the stake (10% by
  default) and barring the address from ever validating again.
- **Never take two of four validators down at once.** The chain needs more
  than 2/3 of the stake to make blocks: with four equal validators, one may
  be down, two stop the chain. Upgrade, back up and reboot one host at a time.
  (With seven, two may be down; see the table below.)
- **Start a restored or wiped validator only while its peers are reachable.**
  On start a validator syncs for 3 s with the first peer to recover its own
  earlier events; if it reaches nobody, it may sign a new event beside an old
  one, which is equivocation.
- **Keep the keystore and its password apart.** The keystore is encrypted
  (scrypt + XChaCha20-Poly1305); keep a copy offline and the password in a
  password manager. Backups of the chain data contain neither.

## Hosts

- 4 validator VPS hosts (the smallest network that survives one failure),
  in different data centres if possible; 1 more for the public RPC is
  optional but keeps the validators off the internet's request load. For
  zero downtime: 7 validators and 2 RPC hosts (below).
- Debian 12 or Ubuntu 22.04 or newer (systemd 249+), x86_64 or arm64.
- A full virtual machine (KVM, Xen, Hyper-V or bare metal), not a
  container-type VPS (OpenVZ, LXC). The service reads its key through
  systemd credentials, and those need a kernel with tmpfs ACLs, which
  container hosts often lack.
- Rough size per host for a testnet: 4 vCPU, 8 GB RAM, 100 GB SSD. A node
  keeps a 256 MB block cache and up to 64 MB of parsed keys; under load,
  signature checks use most of the CPU and every transfer adds about 3.5 KB
  of chain data. Measure your own load before sizing a mainnet.
- Each host needs a public (or private-network) address the others can reach
  on the P2P port (default 30303/tcp).

## 1. Build the binary

On a host of the same OS and architecture as the VPS hosts (one VPS can build
for all of them; building RocksDB needs about 4 GB of RAM):

```bash
sudo apt install -y build-essential pkg-config cmake clang libclang-dev git curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
git clone https://github.com/suryaguntursuprapto/Thunder-Blockchain.git
cd Thunder-Blockchain
cargo build --release --locked -p thunder-cli   # rust-toolchain.toml picks Rust 1.101
```

If the build stops with `Killed signal terminated program cc1plus`, the
compiler ran out of memory (RocksDB's C++ files are large; 8 parallel jobs
in 4 GB of RAM were killed): build with fewer jobs, `cargo build --release --locked -j 2 -p thunder-cli`,
or add swap.

The binary is `target/release/thunder-cli`. Copy it with the `deploy/`
directory to every host (`scp -r target/release/thunder-cli deploy/ root@host:/root/thunder/`).

## 2. Install (every host)

```bash
cd /root/thunder/deploy
./install.sh /root/thunder/thunder-cli
```

## 3. Create the node key (every host)

```bash
umask 077
read -rs -p 'Keystore password (10+ characters): ' pw; echo
printf '%s' "$pw" > /etc/thunder/keystore.password; unset pw
thunder-cli node keystore --out /etc/thunder/node.keystore \
    --password-file /etc/thunder/keystore.password
```

It prints the node's **address** and **public key**. Both files stay
root-only (0600); systemd hands them to the service. Copy
`/etc/thunder/node.keystore` somewhere offline now.

## 4. Create the genesis (once, on any one machine)

Collect the four validators' public keys, choose a chain id of your own
(100 is the Thunder testnet the browser wallet signs for), and fund the
faucet's address if the RPC host runs one:

```bash
thunder-cli node genesis --chain-id 4242 --out genesis.json \
    --validator <public-key-1> --validator <public-key-2> \
    --validator <public-key-3> --validator <public-key-4> \
    --account <rpc-host-address>=1000000 \
    --treasury <development-fund-address>
```

Where each block's income goes is fixed here, for the life of the network:

| Income | Goes to |
| --- | --- |
| Base fee (the price every transaction pays per gas) | Burned, except `--developer-share` percent (default 20) of a successful contract call's, paid to the account that deployed the contract |
| Tips (above the base fee) and the block subsidy (`--block-subsidy`, 0.01 THDR) | Half to a validator picked by stake, half to `--treasury` |
| The validator's half | Shared with its delegators by stake; the validator keeps `--delegation-commission` percent (default 10) of their part |

Without `--treasury`, the treasury's half is burned (tips) or never created
(subsidy). Keep the treasury key offline, held by more than one person: the
chain has no multisig, so whoever holds that key holds the fund.

Holders who do not run a validator delegate to one with
`thunder-cli tx delegate --validator <address> --amount <THDR>` (one
validator at a time; `tx unstake` ends it, with the usual unbonding). Their
coins vote with that validator and are slashed with it if it cheats.

It prints the **network id**. Copy `genesis.json` to every host:

```bash
install -m 0640 -o root -g thunder genesis.json /etc/thunder/genesis.json
```

## 5. Configure (every host)

Edit `/etc/thunder/node.env`:

- `THUNDER_GENESIS_HASH`: the network id from step 4.
- `THUNDER_EXTRA_ARGS`: a `--bootnode IP:30303` for every other host. On the
  RPC host also `--faucet` and `--rpc-cors-origin https://your-site`.
  The faucet pays one address, and one client (IP address, or IPv6 /64),
  once per `--faucet-cooldown`, and at most `--faucet-hourly` THDR an hour
  in all. Behind a load balancer on another host, name it with
  `--rpc-trusted-proxy <ip>` so the faucet reads the client from
  `X-Forwarded-For`; nginx on the same host is trusted already. The
  backup RPC node in `nginx/thunder-rpc.conf` (10.0.0.12) is reached from
  the nginx host's private address: if it runs the faucet, give it
  `--rpc-trusted-proxy` with that address, or every request counts as one
  client.
  `--max-pending-per-sender` (default 5, at most 1000) lets one account keep
  more transactions waiting, for an exchange or a service that sends many.

## 6. Firewall (every host)

```bash
apt install -y ufw
P2P_PORT=30303 SSH_PORT=22 PUBLIC_RPC=no ./firewall.sh    # validators
P2P_PORT=30303 SSH_PORT=22 PUBLIC_RPC=yes ./firewall.sh   # RPC host
```

It refuses to run if `SSH_PORT` is not the port of your current SSH session.

## 7. Start

Start the validators first, then the RPC host:

```bash
systemctl enable --now thunder-node
journalctl -u thunder-node -f              # follow the log
curl -s http://127.0.0.1:8080/health       # height, epoch, round, peers
```

Each validator should report 3 or more peers and `"is_validator": true`.
An idle network makes no blocks; send a transaction to see the height move.

If the log says `Cannot read keystore /run/credentials/...: Permission
denied`, the kernel has no tmpfs ACL support
(`grep TMPFS_POSIX_ACL /boot/config-$(uname -r)` shows it unset), so the
`thunder` user cannot open its credentials. Move to a full virtual machine;
do not loosen the keystore's permissions to work around it.

## 8. Public RPC with HTTPS (RPC host)

Point a DNS name (say `rpc.example.com`) at the RPC host, then:

```bash
apt install -y nginx certbot python3-certbot-nginx
install -m 0644 nginx/thunder-rpc.conf /etc/nginx/sites-available/thunder-rpc
sed -i 's/rpc.example.com/rpc.your-domain/' /etc/nginx/sites-available/thunder-rpc
ln -s /etc/nginx/sites-available/thunder-rpc /etc/nginx/sites-enabled/
nginx -t && systemctl reload nginx
certbot --nginx -d rpc.your-domain        # adds TLS and the HTTPS redirect
curl -s https://rpc.your-domain/health
```

On a single RPC host, delete the `backup` line of `upstream thunder_nodes`
in that file; with two, see [Zero-downtime layout](#zero-downtime-layout).

Each client address gets 20 requests a second (bursts of 40) and 16 open
connections; `/metrics` and all other paths answer 404. Keep the validators'
RPC private: they need no nginx.

## 9. Backups

```bash
systemctl edit thunder-backup.timer   # a different hour on every validator:
#   [Timer]
#   OnCalendar=
#   OnCalendar=*-*-* 04:00:00 UTC
systemctl enable --now thunder-backup.timer
systemctl start thunder-backup.service    # one backup now, to test it
ls -lh /var/backups/thunder
```

The node stops for the copy (seconds to minutes, growing with the chain) and
starts again. Seven archives are kept (`KEEP=` in the service to change).
Copy them off the host as well (rsync, object storage).

**Restore** (only this host, and with its peers up):

```bash
systemctl stop thunder-node
mv /var/lib/thunder/data /var/lib/thunder/data.broken
tar -C /var/lib/thunder -xzf /var/backups/thunder/data-<stamp>.tar.gz
chown -R thunder:thunder /var/lib/thunder/data
systemctl start thunder-node
```

A node with no data at all also catches up from its peers; a backup only
makes that faster.

## 10. Monitoring

```bash
apt install -y prometheus prometheus-node-exporter
install -m 0644 monitoring/prometheus.yml /etc/prometheus/prometheus.yml
install -m 0644 monitoring/thunder-alerts.yml /etc/prometheus/thunder-alerts.yml
promtool check config /etc/prometheus/prometheus.yml
systemctl restart prometheus
```

Set `role: rpc` in `prometheus.yml` on the RPC host. The alerts cover a down
node, a chain that stalls while transactions wait, too few peers, a validator
leaving the committee, any slashing, RPC internal errors and a filling disk.
Route them with Alertmanager to wherever you will see them.

## Zero-downtime layout

Four validators survive one host down, but not one being upgraded *and*
another failing. Blocks need more than 2/3 of the stake to sign:

| Equal validators | May be down at once | Upgrade one, and still survive |
| --- | --- | --- |
| 4 | 1 | no other failure |
| 7 | 2 | one more failure |
| 10 | 3 | two more failures |

So a network that must not stop runs **7 validators**, in at least three
data centres or providers, with stakes kept close to equal (one validator
above 1/3 of the stake can stop the chain alone).

A validator cannot have a hot standby: two machines with one keystore
equivocate and are slashed (rules above). Redundancy comes from the number
of validators, never from failover of one.

The RPC is what users see, so it runs on **two RPC hosts** (non-validators,
`PUBLIC_RPC=yes`), A and B, each with its own node and nginx:

1. In each host's `/etc/thunder/node.env`, set `THUNDER_RPC_HOST` to the
   host's private address, and run the firewall with the other host as peer:
   `PUBLIC_RPC=yes RPC_PEER=<other host's private address> ./firewall.sh`.
2. In each host's `nginx/thunder-rpc.conf`, put the other host's private
   address in the `backup` line of `upstream thunder_nodes`. A restarting
   node's requests then go to the other node, retried once by nginx.
3. Put both hosts behind one name that fails over by itself: the provider's
   load balancer (health check `GET /health`) or a floating IP. Two DNS A
   records alone are not enough: clients keep using a dead address until
   their DNS cache expires.

Then a release goes out with nothing down: RPC host A, wait for its
`/health`, RPC host B, then the validators one at a time (below). Releases
that need a new network (they say so) cannot be rolled out this way; rule
changes on a running network go through a scheduled upgrade instead.

## Upgrading

One host at a time, validators last:

```bash
./install.sh /root/thunder/thunder-cli    # new binary; settings are kept
systemctl restart thunder-node
curl -s http://127.0.0.1:8080/health      # wait for its peers and height
```

Move to the next host only when this one is back with its peers. A version
that changes the genesis or data format says so in its release notes and
needs a new network.

## Scheduling a network upgrade (hard fork)

A release that changes the rules every node applies (a hard fork) ships
the change as a named upgrade, switched off until a block height the
network agrees on. Blocks below that height keep the old rules; from it on,
every node uses the new ones. This switches all nodes at once, without a new
network.

The heights are in the `upgrades` section of the genesis file (`new-rule`
stands for the name in the release notes):

```json
"upgrades": {
  "noop": 0,
  "new-rule": 250000
}
```

The section is not part of the network id, so it can be edited on a running
network: `--genesis-hash` stays the same. A network made with `node genesis`
starts with every upgrade the binary knows at 0.

1. **Install the release on every host**, one at a time as above, with
   the genesis file unchanged. The new rule is still off.
2. **Pick the height.** It must be above the height of every node (see
   `/health`), with room for steps 3 and 4. An idle network makes no blocks,
   so a height is not a date: choose one well ahead.
3. **Add it to `/etc/thunder/genesis.json` on every host**, the same name
   and the same height, then `systemctl restart thunder-node` one host at a
   time. Check that `/health` shows it under `upgrades.next`.
4. **Check that all nodes agree**: `thunder_peers_upgrade_mismatch` must be
   0 on every node. A node with another schedule is logged as `switches
   upgrade "..." on at another height` and is dropped by its peers when the
   rules start to differ.
5. **Wait for the height.** From it on, `/health` lists the upgrade under
   `upgrades.active`.

Before the height, the upgrade can still be moved or taken out: change the
file on every host again. Once a node has made the block at that height, it
refuses to start with a schedule that changes it, because that would change
blocks it already made.

If validators with more than a third of the stake have not scheduled the
upgrade, the others drop them at the height and the chain stops there,
rather than splitting in two. Add the missing schedule and restart them, and
the chain goes on.

Rehearse on a testnet first, with the `noop` upgrade, which changes
nothing.

### Upgrades this release knows

| Name | What changes from its height on |
|---|---|
| `noop` | Nothing: for rehearsing. |
| `stake-adds-up` | A stake below `min_stake` stays in the pool, and a later stake that brings the total to the minimum makes the account a validator with the total. Before, only the last stake counted. |
| `validator-commitment` | Every block keeps a hash of the validator set, the unbonding queue and the slashed validators in the state, so the state root covers them. A node that derived them differently fails at the next block instead of drifting, and a node whose stored records do not match refuses to start. |
| `validator-share-cap` | Once there are at least 4 validators, a delegation that would lift a validator above 33% of all stake fails (the fee is still paid). Wallets read the cap from `thunder_getSystemInfo` (`validator_share_cap`) and refuse such a delegation before sending it. |
| `partial-unstake` | An Unstake may name an amount (data `withdraw` followed by the amount as a little-endian u64): that much of the own stake, or of the delegation, starts unbonding and the rest keeps earning. The own stake left must be 0 or at least `min_stake`; the last validator may take out part of its stake. Before the height, nodes refuse such an Unstake rather than run it as an unstake of everything. `thunder_getSystemInfo` says whether it is on (`partial_unstake`). |
| `stake-share-cap` | The 33% cap of `validator-share-cap` also holds for a validator topping up its own stake. Rewards still add up past it: the cap stops new coins and takes none away. |

A network made with this release's `node genesis` has all of them at 0.
A running network keeps its old rules until it schedules them as above.

## Moving a validator to a new host

1. Install the new host (steps 1, 2, 5, 6) without starting it.
2. Stop the old one and make sure it stays stopped: `systemctl disable --now thunder-node`.
3. Copy `/etc/thunder/node.keystore`, `keystore.password` and `genesis.json` to the new host.
4. Start it; update the other hosts' `--bootnode` lists to the new address.
