use std::{env, error::Error, io};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => crate_scout::run().await,
        [flag] if flag == "--debug" => crate_scout::run_with_debug().await,
        #[cfg(feature = "scenario")]
        [flag, path] if flag == "--headless-scenario" => {
            let scenario = serde_json::from_reader(std::fs::File::open(path)?)?;
            let result = crate_scout::scenario::run(scenario).await?;
            serde_json::to_writer(io::stdout().lock(), &result)?;
            println!();
            Ok(())
        }
        [flag] if flag == "--help" || flag == "-h" => {
            println!("Usage: crate-scout [--debug]");
            #[cfg(feature = "scenario")]
            println!("       crate-scout --headless-scenario <json-file>");
            Ok(())
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid arguments (see --help)",
        )
        .into()),
    }
}
