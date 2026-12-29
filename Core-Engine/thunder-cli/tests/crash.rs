// ---------------------------------------------------------------------------
//  Crash test: kill the node (SIGKILL, no shutdown) while it writes blocks,
//  start it again, and check that it opens its data and keeps every block it
//  had reported as final.
// ---------------------------------------------------------------------------

#![cfg(unix)]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROUNDS: usize = 8;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Node {
    child: Child,
    rpc: String,
}

impl Node {
    fn start(dir: &std::path::Path, secret: &std::path::Path) -> Self {
        let (p2p, rpc) = (free_port(), free_port());
        let child = Command::new(env!("CARGO_BIN_EXE_thunder-cli"))
            .args(["node", "start", "--faucet", "--faucet-cooldown", "0"])
            .arg("--data-dir")
            .arg(dir)
            .arg("--secret-file")
            .arg(secret)
            .args(["--port", &p2p.to_string(), "--rpc-port", &rpc.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the node");
        let mut node = Self {
            child,
            rpc: format!("http://127.0.0.1:{rpc}"),
        };
        node.wait_until_up();
        node
    }

    fn wait_until_up(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                let mut err = String::new();
                std::io::Read::read_to_string(self.child.stderr.as_mut().unwrap(), &mut err).ok();
                panic!("the node exited ({status}) instead of starting:\n{err}");
            }
            if self
                .call("thunder_blockNumber", serde_json::json!({}))
                .is_some()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the node did not answer within 60 s");
    }

    fn call(&self, method: &str, params: serde_json::Value) -> Option<serde_json::Value> {
        let body =
            serde_json::json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 1 });
        reqwest::blocking::Client::new()
            .post(&self.rpc)
            .timeout(Duration::from_secs(2))
            .json(&body)
            .send()
            .ok()?
            .json::<serde_json::Value>()
            .ok()?
            .get("result")
            .cloned()
    }

    fn height(&self) -> u64 {
        self.call("thunder_blockNumber", serde_json::json!({}))
            .and_then(|r| r["height"].as_u64())
            .unwrap_or(0)
    }

    /// SIGKILL: no chance to flush or clean up.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

#[test]
fn test_a_killed_node_restarts_with_every_final_block() {
    let dir = std::env::temp_dir().join(format!("thunder-crash-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = dir.join("secret");
    std::fs::write(&secret, hex::encode(rand::random::<[u8; 32]>())).unwrap();
    let data = dir.join("data");

    let mut reported = 0u64;
    let mut block_hashes = Vec::new();
    for round in 0..ROUNDS {
        let node = Node::start(&data, &secret);
        let height = node.height();
        assert!(
            height >= reported,
            "round {round}: height {height} < {reported} reported before the crash"
        );
        // Blocks reported before the crash are still the same blocks.
        for (h, hash) in &block_hashes {
            let block = node
                .call("thunder_getBlock", serde_json::json!({ "height": h }))
                .unwrap();
            assert_eq!(&block["hash"], hash, "round {round}: block {h} changed");
        }

        // Keep it writing blocks, then kill it at a random moment.
        let busy_until = Instant::now() + Duration::from_millis(300 + rand::random::<u64>() % 900);
        while Instant::now() < busy_until {
            let to = format!("0x{}", hex::encode(rand::random::<[u8; 32]>()));
            node.call(
                "thunder_requestFaucet",
                serde_json::json!({ "address": to, "amount": "1000000000" }),
            );
            let now = node.height();
            if now > reported {
                reported = now;
                if let Some(block) =
                    node.call("thunder_getBlock", serde_json::json!({ "height": now }))
                {
                    block_hashes.push((now, block["hash"].clone()));
                }
            }
        }
        node.kill();
    }
    assert!(reported > 0, "the node never made a block");

    let node = Node::start(&data, &secret);
    assert!(node.height() >= reported);
    node.kill();
    let _ = std::fs::remove_dir_all(&dir);
}
