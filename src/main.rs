use color_eyre::Result;

mod app;
mod config;
pub mod lyrics;
pub mod player;
pub mod scraper;
mod soundproof;
mod spectrum;
mod sponsorblock;

fn main() -> Result<()> {
    color_eyre::install()?;
    app::run()
}
