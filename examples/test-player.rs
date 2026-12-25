//! A media player without sound on the session bus, to look at the shell's card
//! and to try keys. It prints what it is asked to do.
//!
//!     test-player NAME TITLE ARTIST SECONDS [ART_URL]
#[path = "../src/media/fake.rs"]
mod fake;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut next = |what: &str| args.next().ok_or(format!("missing {what}"));
    let name = next("NAME")?;
    let track = fake::Track {
        title: next("TITLE")?,
        artist: next("ARTIST")?,
        length: std::time::Duration::from_secs(next("SECONDS")?.parse()?),
        art: next("ART_URL").unwrap_or_default(),
    };
    let _bus = fake::serve(&name, track, Box::new(|call| println!("{call}"))).await?;
    std::future::pending().await
}
