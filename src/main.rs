fn main() {
    // Before anything can panic, the start of the runtime included: a
    // panic never prints its message.
    ms_purview_cli::panics::install();
    // What `#[tokio::main]` builds.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            eprintln!("Error: purview could not start its runtime");
            std::process::exit(1);
        }
    };
    let code = runtime.block_on(ms_purview_cli::cli::execute());
    std::process::exit(code);
}
