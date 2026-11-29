//! The `control` command. Everything it runs lives in the library.
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    // Print the message, not io::Error's Debug form ("Custom { kind: Other, … }").
    match control::run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
