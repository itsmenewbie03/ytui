use color_eyre::Result;

mod app;
mod config;
pub mod lyrics;
mod mix;
mod onnx;
pub mod player;
pub mod scraper;
mod soundproof;
mod spectrum;
mod sponsorblock;
mod stem;
mod vocal;

fn main() -> Result<()> {
    color_eyre::install()?;
    app::run()
}
