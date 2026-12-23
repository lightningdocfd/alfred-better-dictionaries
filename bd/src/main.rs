//! `bd`: importer, search index and lookup for the Better Dictionaries Alfred workflow.
mod appledict;
mod cache;
mod cli;
mod dict;
mod env;
mod graph;
mod import;
mod index;
mod item;
mod jobs;
#[cfg(target_os = "macos")]
mod legacy_server;
mod lookup;
#[cfg_attr(not(test), expect(dead_code, reason = "callers not merged yet"))]
mod markup;
mod migrate;
mod pack;
mod pkg;
mod query;
mod reset;
mod retry;
mod say;
mod scope;
mod setup;
mod store;
mod text;
mod ui;

fn main() {
    if let Err(e) = cli::run(std::env::args().skip(1).collect()) {
        eprintln!("error: {e:?}");
        std::process::exit(1);
    }
}
