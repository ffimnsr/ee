//! Clap parse and command-tree tests grouped by command family.

use clap::CommandFactory;

mod agent;
mod editor;
mod help;
mod trust;

#[test]
fn root_surface_has_exactly_ten_commands() {
    let names = crate::Cli::command()
        .get_subcommands()
        .map(|command| command.get_name().to_string())
        .collect::<Vec<_>>();

    assert_eq!(
        names,
        [
            "agent",
            "ask",
            "trust",
            "secrets",
            "config",
            "runtime",
            "plugins",
            "file",
            "doctor",
            "completions",
        ]
    );
}
