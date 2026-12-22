// ---------------------------------------------------------------------------
//  Thunder Blockchain — Oracle Validator Relayer 👁️
// ---------------------------------------------------------------------------
//  Provides the cross-chain listening service bridging External EVM/Solana
//  networks to the Thunder Blockchain natively via API.
// ---------------------------------------------------------------------------

use serde_json::json;
use sha3::{Digest, Keccak256};
use std::error::Error;
use std::time::Duration;
use thunder_core::crypto::KeyPair;
use tokio::time::sleep;
use tracing::{info, warn};

// Placeholder configuration for RPC endpoints
const ETHEREUM_RPC: &str = "wss://ethereum-rpc-endpoint.local";
const THUNDER_RPC: &str = "http://127.0.0.1:8080";
const VAULT_ADDRESS: &str = "0x0000000000000000000000000000000000000000";

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt::init();

    info!("Starting Thunder Validator Relayer Node ⚡");
    info!("Target EVM Provider: {}", ETHEREUM_RPC);
    info!("Target Thunder Provider: {}", THUNDER_RPC);

    // Bootstrap local Oracle KeyPair (In production, load from encrypted vault)
    let oracle_keypair = KeyPair::generate();
    let oracle_address = oracle_keypair.address();
    info!(
        "Oracle Public Address (Thunder): {}",
        hex::encode(&oracle_address[..16])
    );

    let evm_task = tokio::spawn(async move {
        if let Err(e) = poll_external_chains(&oracle_keypair).await {
            warn!("EVM Listener failed: {}", e);
        }
    });

    let thunder_task = tokio::spawn(async {
        if let Err(e) = poll_thunder_blockchain().await {
            warn!("Thunder Listener failed: {}", e);
        }
    });

    let _ = tokio::join!(evm_task, thunder_task);

    Ok(())
}

async fn poll_external_chains(_oracle_key: &KeyPair) -> Result<(), Box<dyn Error>> {
    info!(
        "🔗 Connecting to Ethereum WebSocket Provider: {}",
        ETHEREUM_RPC
    );

    let vault_address = parse_evm_address(VAULT_ADDRESS)?;
    // topic0 of the event, as an eth_subscribe "logs" filter would use it.
    let deposit_topic = Keccak256::digest(b"Deposit(address,uint256,bytes32)");
    info!(
        "Vault 0x{} · Deposit topic 0x{}",
        hex::encode(vault_address),
        hex::encode(deposit_topic)
    );

    info!("👂 Subscribed to Vault.sol `Deposit` events on EVM...");

    // In production: Stream logs via Ws Subscription
    // let mut stream = provider.subscribe_logs(&filter).await?;
    // while let Some(log) = stream.next().await {
    //     info!("Detected Deposit Lock! EVM Tx Hash: {:?}", log.transaction_hash);
    //
    //     // Generate Native Mint Payload Signature!
    //     let payload = format!("MINT:{}:{}:{}", log.transaction_hash.unwrap(), vault_address, 1000);
    //     let signature = oracle_key.sign(payload.as_bytes());
    //
    //     // Submit to Thunder JSON-RPC
    //     submit_mint_to_thunder(&payload, signature.to_vec(), oracle_key.public_key_bytes()).await?;
    // }

    loop {
        sleep(Duration::from_secs(10)).await;
    }
}

/// A 20-byte EVM address from its 0x-prefixed hex form.
fn parse_evm_address(s: &str) -> Result<[u8; 20], Box<dyn Error>> {
    let hex_part = s
        .strip_prefix("0x")
        .ok_or("EVM address must start with 0x")?;
    let bytes = hex::decode(hex_part)?;
    bytes
        .try_into()
        .map_err(|_| "EVM address must be 20 bytes".into())
}

#[allow(dead_code)]
async fn submit_mint_to_thunder(
    payload: &str,
    sig: Vec<u8>,
    pubkey: Vec<u8>,
) -> Result<(), Box<dyn Error>> {
    let _rpc_body = json!({
        "jsonrpc": "2.0",
        "method": "thunder_bridgeMint",
        "params": [
            hex::encode(payload),
            hex::encode(sig),
            hex::encode(pubkey)
        ],
        "id": 1
    });

    info!("🚀 Broadcasting Oracle Signature to Thunder Blockchain...");

    // In production: execution
    // let _res = reqwest::Client::new().post(THUNDER_RPC).json(&rpc_body).send().await?;

    Ok(())
}

async fn poll_thunder_blockchain() -> Result<(), Box<dyn Error>> {
    info!("⚡ Connecting to Thunder JSON-RPC Node: {}", THUNDER_RPC);

    // In production, this would make JSON-RPC HTTP loops
    // tracing wrapped asset 'Burn' executions triggered by the ThunderVM.

    loop {
        sleep(Duration::from_secs(15)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deposit_topic_and_address() {
        // keccak256("Transfer(address,address,uint256)"), the well-known ERC-20 topic.
        assert_eq!(
            hex::encode(Keccak256::digest(b"Transfer(address,address,uint256)")),
            "ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
        );
        assert_eq!(parse_evm_address(VAULT_ADDRESS).unwrap(), [0u8; 20]);
        assert!(parse_evm_address("0x1234").is_err());
        assert!(parse_evm_address("1234567890123456789012345678901234567890").is_err());
    }
}
