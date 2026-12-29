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
mod markup;
mod migrate;
mod pack;
mod pkg;
// Only macOS has a caller; elsewhere it is built for its tests.
#[cfg(any(target_os = "macos", test))]
mod procargs;
mod query;
mod reset;
mod retry;
mod sanitize;
mod say;
mod scope;
mod setup;
mod store;
mod sweep;
mod text;
mod ui;

fn main() {
    if let Err(e) = cli::run(std::env::args_os().skip(1).collect()) {
        eprintln!("error: {e:?}");
        std::process::exit(1);
    }
}
