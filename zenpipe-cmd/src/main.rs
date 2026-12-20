#![forbid(unsafe_code)]

//! zenpipe CLI — replace ImageMagick, libvips, and Pillow with one binary.
//!
//! See CLI-SPEC.md for the full specification.

whereat::define_at_crate_info!();

mod args;
mod batch;
mod convert;
mod error;
mod info;
mod job_json;
mod process;
mod studio;

use std::process::ExitCode;

fn main() -> ExitCode {
    zenpipe::format::enable_simd_accelerators();
    // Initialize rayon thread pool globally. All parallel work (fan-out,
    // batch, srcset) shares this pool. Default: one thread per logical core.
    rayon::ThreadPoolBuilder::new()
        .build_global()
        .expect("failed to initialize rayon thread pool");

    let cli = args::parse();
    match cli.command {
        args::Command::Process(opts) => process::run(*opts),
        args::Command::Job(opts) => job_json::run(*opts),
        args::Command::Info(opts) => info::run_info(opts),
        args::Command::Compare(opts) => info::run_compare(opts),
        args::Command::Serve(opts) => studio::run(opts),
    }
}
