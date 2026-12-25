//! A BlueZ without a radio on a private system bus, for the Bluetooth page.
#[path = "../src/bluetooth/fake.rs"]
mod fake;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let _bus = fake::serve().await?;
    std::future::pending().await
}
