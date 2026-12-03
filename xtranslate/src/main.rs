//! `cargo xtranslate` argv normalisation + dispatch. Exit codes: 0 success,
//! 1 check/gate failure, 2 usage error (the cargo-xcheck convention).

use std::process::ExitCode;

use cargo_xtranslate::{codegen, expand, infer, init, survey};

fn usage() {
    eprintln!(
        "usage: cargo xtranslate <infer|codegen|init|survey|expand|version> [args]\n\
         \x20        xtranslate infer   --config <cfg> [--stage a|b|ab] [--typing-out ...] ...\n\
         \x20        xtranslate codegen --config <cfg>\n\
         \x20        xtranslate init    --config <cfg> [--write] [--force]\n\
         \x20        xtranslate survey  --config <cfg> [--out <md>] [--exclude <rel>...]\n\
         \x20        xtranslate expand  --manifest <Cargo.toml> [--target lib|<bin>|all]"
    );
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("xtranslate") {
        args.remove(0);
    }
    if matches!(
        args.first().map(String::as_str),
        Some("--version" | "-V" | "version")
    ) {
        println!("{}", cargo_xtranslate::version());
        return ExitCode::SUCCESS;
    }
    let Some(command) = args.first().cloned() else {
        usage();
        return ExitCode::from(2);
    };
    // Everything after the subcommand parses inside that subcommand's CLI.
    let rest: Vec<String> = args[1..].to_vec();

    let result = match command.as_str() {
        "infer" => infer::main_try(&rest),
        "codegen" => codegen::main_try(&rest),
        "init" => init::main_try(&rest),
        "survey" => survey::main_try(&rest),
        "expand" => expand::main_try(&rest),
        other => {
            eprintln!("unknown subcommand {other}");
            usage();
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("xtranslate {command}: {msg}");
            ExitCode::from(1)
        }
    }
}
