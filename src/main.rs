#[tokio::main]
async fn main() {
    // Before anything can panic: a panic never prints its message.
    ms_purview_cli::panics::install();
    std::process::exit(ms_purview_cli::cli::execute().await);
}
