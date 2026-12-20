//! `[Kore-only]` terminal block wake helper (`kore wake`).

use anyhow::Result;

use crate::client::KoreClient;

pub async fn cmd_wake(
    client: &KoreClient,
    target: &str,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let resp = client.wake_block(target, node).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("woken {target}");
    }
    Ok(())
}
