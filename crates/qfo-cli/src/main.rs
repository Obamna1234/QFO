//! `qfo` command-line interface. Milestone 1 only prints its version.

fn usage() -> String {
    format!(
        "qfo {} - Quick File Organiser\n\nUsage: qfo [--help | --version]",
        env!("CARGO_PKG_VERSION")
    )
}

fn main() {
    // Only used to pick a subcommand, never for a security decision.
    // nosemgrep: rust.lang.security.args.args
    match std::env::args().nth(1).as_deref() {
        Some("--version" | "-V") => println!("qfo {}", env!("CARGO_PKG_VERSION")),
        None | Some("--help" | "-h") => println!("{}", usage()),
        Some(_) => {
            eprintln!("{}", usage());
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn usage_names_the_program() {
        assert!(super::usage().starts_with("qfo "));
    }
}
