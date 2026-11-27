//! exodus — plan and automate your exodus from US vendors to European alternatives.

mod catalog;
mod cli;
mod migrate;
mod plan;
mod scan;
mod state;
mod tui;

fn main() {
    if let Err(e) = cli::run() {
        eprintln!("{} {e:#}", console::style("exodus:").red().bold());
        std::process::exit(1);
    }
}
