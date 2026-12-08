use color_eyre::Result;

mod app;
mod config;
pub mod lyrics;
mod mix;
pub mod player;
pub mod scraper;
mod soundproof;
mod spectrum;
mod sponsorblock;
mod vocal;

fn main() -> Result<()> {
    color_eyre::install()?;
    app::run()
}
