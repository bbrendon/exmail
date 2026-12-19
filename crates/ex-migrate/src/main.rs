use clap::Parser;

#[tokio::main]
async fn main() {
    ex_migrate::cli::init_logging();
    let cli = ex_migrate::cli::Cli::parse();
    match ex_migrate::cli::run(cli).await {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(2);
        }
    }
}
