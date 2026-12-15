#![forbid(unsafe_code)]
//! SigmaOS-dependency-conflict-resolver — apt dependency CLI.
//!
//! Commands:
//!   deps <pkg>              — dependency relations (depends/conflicts/...)
//!   conflicts <pkg>         — Conflicts+Breaks targets
//!   simulate <pkg>          — apt-get -s install plan + problems
//!   check <pkg>             — deps + simulate summary in one view
//!
//! Backends: apt-cache / apt-get (env overrides SIGMAOS_APT_CACHE,
//! SIGMAOS_APT_GET).

use std::process::ExitCode;

use dependency_conflict_resolver::{
    group_by_relation, package_conflicts, package_deps, simulate_install,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-dependency-conflict-resolver: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-dependency-conflict-resolver <command>\n\
         \n\
         commands:\n\
         \x20 deps <pkg>\n\
         \x20 conflicts <pkg>\n\
         \x20 simulate <pkg>\n\
         \x20 check <pkg>";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn print_deps(name: &str) -> Result<(), String> {
    let mut deps = package_deps(name)?;
    deps.name = name.to_string();
    let groups = group_by_relation(&deps);
    for (rel, targets) in groups {
        println!("{}:", rel.as_str());
        for t in targets {
            let alt = deps
                .edges
                .iter()
                .find(|e| e.relation == rel && e.target == t)
                .is_some_and(|e| e.alternative);
            println!("  {}{}", if alt { "| " } else { "  " }, t);
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let Some((cmd, rest)) = args.split_first() else {
        usage();
    };
    let Some(pkg) = rest.first() else {
        return fail(format!("usage: {cmd} <pkg>"));
    };
    match cmd.as_str() {
        "deps" => match print_deps(pkg) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        "conflicts" => match package_conflicts(pkg) {
            Ok(list) => {
                if list.is_empty() {
                    println!("{pkg}: no Conflicts/Breaks entries");
                } else {
                    for c in list {
                        println!("{c}");
                    }
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "simulate" => match simulate_install(pkg) {
            Ok(r) => {
                println!("# install plan for {pkg}");
                for p in &r.to_install {
                    println!("+ {p}");
                }
                for p in &r.to_remove {
                    println!("- {p}");
                }
                for u in &r.unmet {
                    println!("! unmet: {u}");
                }
                for b in &r.blocked {
                    println!("! blocked: {b}");
                }
                if !r.summary.is_empty() {
                    println!("# {}", r.summary);
                }
                if r.has_problems() {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(e) => fail(e),
        },
        "check" => {
            let deps_ok = print_deps(pkg).is_ok();
            match simulate_install(pkg) {
                Ok(r) => {
                    println!(
                        "# {} install(s), {} removal(s), problems={}",
                        r.to_install.len(),
                        r.to_remove.len(),
                        r.has_problems()
                    );
                    for u in &r.unmet {
                        println!("! unmet: {u}");
                    }
                    if deps_ok && !r.has_problems() {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                Err(e) => {
                    if !deps_ok {
                        fail(format!("{pkg}: {e}"))
                    } else {
                        fail(e)
                    }
                }
            }
        }
        _ => usage(),
    }
}
