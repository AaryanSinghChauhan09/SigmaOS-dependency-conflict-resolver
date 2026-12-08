#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-dependency-conflict-resolver: apt dependency analysis.
//!
//! Inspired by `apt-cache depends(1)`/`apt-get -s` and Debian's
//! `apt-rdepends`: parses dependency relations (Depends, PreDepends,
//! Conflicts, Breaks, Replaces, Provides) and simulates installs to
//! surface unmet dependencies and conflicts before they happen.

use std::collections::BTreeMap;
use std::process::Command;

/// Dependency relation kinds from Debian policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Relation {
    Depends,
    PreDepends,
    Conflicts,
    Breaks,
    Replaces,
    Provides,
}

impl Relation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Depends => "Depends",
            Self::PreDepends => "PreDepends",
            Self::Conflicts => "Conflicts",
            Self::Breaks => "Breaks",
            Self::Replaces => "Replaces",
            Self::Provides => "Provides",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Depends" => Some(Self::Depends),
            "PreDepends" => Some(Self::PreDepends),
            "Conflicts" => Some(Self::Conflicts),
            "Breaks" => Some(Self::Breaks),
            "Replaces" => Some(Self::Replaces),
            "Provides" => Some(Self::Provides),
            _ => None,
        }
    }
}

/// One dependency edge: `relation -> target` (target may be a `|` group,
/// version constraint, or arch qualifier — kept raw).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepEdge {
    pub relation: Relation,
    /// Raw target spec, e.g. `libc6 (>= 2.34)`, `awk`, `mail-transport-agent`.
    pub target: String,
    /// `|`-prefixed alternative within a Depends group (apt-cache depends).
    pub alternative: bool,
}

/// Dependency set for one package (from `apt-cache depends` or `show`).
#[derive(Debug, Clone, Default)]
pub struct PackageDeps {
    /// Package name this was collected for.
    pub name: String,
    /// Edges keyed by relation.
    pub edges: Vec<DepEdge>,
}

impl PackageDeps {
    /// All targets for a relation.
    pub fn targets(&self, rel: Relation) -> Vec<&str> {
        self.edges
            .iter()
            .filter(|e| e.relation == rel)
            .map(|e| e.target.as_str())
            .collect()
    }

    /// Conflicting/breaking targets — what would block co-install.
    pub fn conflicts_with(&self) -> Vec<&str> {
        let mut out = self.targets(Relation::Conflicts);
        out.extend(self.targets(Relation::Breaks));
        out
    }

    /// Hard dependency targets (Depends + PreDepends, `|` alternatives
    /// kept as one edge).
    pub fn required(&self) -> Vec<&str> {
        let mut out = self.targets(Relation::Depends);
        out.extend(self.targets(Relation::PreDepends));
        out
    }
}

/// Parse `apt-cache depends <pkg>` output:
/// `  Depends: libc6
///    |Depends: libfoo
///   Conflicts: bar`
/// Continuation `|` prefix marks alternatives.
pub fn parse_apt_depends(text: &str) -> PackageDeps {
    let mut deps = PackageDeps::default();
    let mut current_rel: Option<Relation> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // `|Depends: target` or `Depends: target`
        let (alt, body) = if let Some(rest) = line.strip_prefix('|') {
            (true, rest.trim_start())
        } else {
            (false, line)
        };
        if let Some((field, target)) = body.split_once(':') {
            if let Some(rel) = Relation::parse(field.trim()) {
                current_rel = Some(rel);
                if !target.trim().is_empty() {
                    deps.edges.push(DepEdge {
                        relation: rel,
                        target: target.trim().to_string(),
                        alternative: alt,
                    });
                }
                continue;
            }
        }
        // Continuation line under a `|` field with no new field name.
        if let (true, Some(rel)) = (alt, current_rel) {
            deps.edges.push(DepEdge {
                relation: rel,
                target: body.to_string(),
                alternative: true,
            });
        }
    }
    deps
}

/// Parse `apt-cache show <pkg>` stanza fields (Depends:, Conflicts: etc.
/// as comma-separated lists on one line).
pub fn parse_apt_show_fields(text: &str) -> PackageDeps {
    let mut deps = PackageDeps::default();
    for raw in text.lines() {
        let line = raw.trim();
        let Some((field, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(rel) = Relation::parse(field.trim()) else {
            continue;
        };
        for item in rest.split(',') {
            // `a | b` inside one field is an alternative group.
            for (i, alt) in item.split('|').enumerate() {
                let t = alt.trim();
                if !t.is_empty() {
                    deps.edges.push(DepEdge {
                        relation: rel,
                        target: t.to_string(),
                        alternative: i > 0,
                    });
                }
            }
        }
    }
    deps
}

/// Result of `apt-get -s install <pkg>` simulation.
#[derive(Debug, Clone, Default)]
pub struct SimResult {
    /// Packages apt would install (`Inst` lines).
    pub to_install: Vec<String>,
    /// Packages apt would remove (`Remv` lines).
    pub to_remove: Vec<String>,
    /// Packages kept back / not upgraded.
    pub kept_back: Vec<String>,
    /// Unmet-dependency error lines.
    pub unmet: Vec<String>,
    /// Packages "not going to be installed" (conflict side).
    pub blocked: Vec<String>,
    /// Summary line like "N upgraded, M newly installed".
    pub summary: String,
}

impl SimResult {
    /// True when the simulation surfaced dependency problems.
    pub fn has_problems(&self) -> bool {
        !self.unmet.is_empty() || !self.blocked.is_empty()
    }
}

/// Parse `apt-get -s` output.
pub fn parse_apt_simulation(text: &str) -> SimResult {
    let mut r = SimResult::default();
    let mut in_unmet = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        let t = line.trim();
        if t.is_empty() {
            in_unmet = false;
            continue;
        }
        if let Some(rest) = t.strip_prefix("Inst ") {
            // Inst name (version repo [arch])
            let name = rest.split_whitespace().next().unwrap_or("");
            if !name.is_empty() {
                r.to_install.push(name.to_string());
            }
            in_unmet = false;
            continue;
        }
        if let Some(rest) = t.strip_prefix("Remv ") {
            let name = rest.split_whitespace().next().unwrap_or("");
            if !name.is_empty() {
                r.to_remove.push(name.to_string());
            }
            continue;
        }
        if t.starts_with("Conf ") {
            continue; // configuration step, not interesting
        }
        if t.contains("The following packages have unmet dependencies") {
            in_unmet = true;
            continue;
        }
        if t.contains("but it is not going to be installed") {
            // e.g. "  foo : Conflicts: bar"
            let name = t.split(':').next().unwrap_or("").trim();
            if !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) {
                // skip leading bullet/number chars
                let name = name.trim_start_matches(|c: char| {
                    !c.is_alphanumeric() && c != '-' && c != '_' && c != '+' && c != '.'
                });
                if !name.is_empty() {
                    r.blocked.push(name.to_string());
                }
            }
            continue;
        }
        if in_unmet {
            r.unmet.push(t.to_string());
            continue;
        }
        if t.contains("upgraded,") || t.contains("newly installed") {
            r.summary = t.to_string();
        }
    }
    r
}

/// Merge per-relation targets into a lookup map.
pub fn group_by_relation(deps: &PackageDeps) -> BTreeMap<Relation, Vec<String>> {
    let mut map: BTreeMap<Relation, Vec<String>> = BTreeMap::new();
    for e in &deps.edges {
        map.entry(e.relation).or_default().push(e.target.clone());
    }
    map
}

/// apt-cache binary (`$SIGMAOS_APT_CACHE` override).
pub fn apt_cache_bin() -> String {
    std::env::var("SIGMAOS_APT_CACHE").unwrap_or_else(|_| "apt-cache".into())
}

/// apt-get binary (`$SIGMAOS_APT_GET` override).
pub fn apt_get_bin() -> String {
    std::env::var("SIGMAOS_APT_GET").unwrap_or_else(|_| "apt-get".into())
}

fn run_stdout(bin: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {bin}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        Err(format!(
            "{bin} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Live dependency query for a package (depends output).
pub fn package_deps(name: &str) -> Result<PackageDeps, String> {
    let text = run_stdout(&apt_cache_bin(), &["depends", name])?;
    let mut d = parse_apt_depends(&text);
    d.name = name.to_string();
    Ok(d)
}

/// Live conflict/break query via `apt-cache show`.
pub fn package_conflicts(name: &str) -> Result<Vec<String>, String> {
    let text = run_stdout(&apt_cache_bin(), &["show", name])?;
    let d = parse_apt_show_fields(&text);
    Ok(d.conflicts_with().into_iter().map(str::to_string).collect())
}

/// Dry-run install simulation.
pub fn simulate_install(name: &str) -> Result<SimResult, String> {
    // -s simulate, -o Debug::NoLocking=1 to avoid lock contention,
    // --no-install-recommends keeps the plan minimal.
    let text = run_stdout(
        &apt_get_bin(),
        &[
            "-s",
            "-o",
            "Debug::NoLocking=1",
            "install",
            "--no-install-recommends",
            name,
        ],
    )?;
    Ok(parse_apt_simulation(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_depends_output() {
        let text = "bash\n  Depends: libc6\n  Depends: libtinfo6\n  |Depends: libncursesw6\n  PreDepends: dash\n  Conflicts: bash-static\n";
        let d = parse_apt_depends(text);
        assert_eq!(d.targets(Relation::Depends).len(), 3);
        assert_eq!(d.targets(Relation::PreDepends), vec!["dash"]);
        assert_eq!(d.conflicts_with(), vec!["bash-static"]);
        let alts: Vec<&DepEdge> = d.edges.iter().filter(|e| e.alternative).collect();
        assert_eq!(alts.len(), 1);
        assert_eq!(alts[0].target, "libncursesw6");
        assert_eq!(alts[0].relation, Relation::Depends);
    }

    #[test]
    fn parse_show_fields() {
        let text = "Package: foo\nVersion: 1.0\nDepends: libc6 (>= 2.34), libbar | libbaz\nConflicts: oldfoo\nBreaks: ancient (< 1.0)\nProvides: virtual-foo\n";
        let d = parse_apt_show_fields(text);
        assert_eq!(d.targets(Relation::Conflicts), vec!["oldfoo"]);
        assert_eq!(d.targets(Relation::Breaks), vec!["ancient (< 1.0)"]);
        assert_eq!(d.targets(Relation::Provides), vec!["virtual-foo"]);
        assert_eq!(d.required().len(), 3);
    }

    #[test]
    fn parse_simulation() {
        let text = "Reading package lists... Done\n\
                    The following packages will be REMOVED:\n\
                      oldlib\n\
                    The following NEW packages will be installed:\n\
                      libnew foo\n\
                    The following packages have unmet dependencies:\n\
                      foo : Depends: libmissing (>= 2.0) but it is not installable\n\
                    Inst libnew (1.0 repo [amd64])\n\
                    Inst foo (2.0 repo [amd64])\n\
                    Remv oldlib [1.0]\n\
                    Conf foo (2.0 repo [amd64])\n\
                    0 upgraded, 2 newly installed, 1 to remove and 0 not upgraded.\n";
        let r = parse_apt_simulation(text);
        assert_eq!(r.to_install, vec!["libnew", "foo"]);
        assert_eq!(r.to_remove, vec!["oldlib"]);
        assert_eq!(r.unmet.len(), 1);
        assert!(r.has_problems());
        assert!(r.summary.contains("newly installed"));
    }

    #[test]
    fn grouping_by_relation() {
        let d = parse_apt_depends("x\n  Depends: a\n  Depends: b\n  Conflicts: c\n");
        let g = group_by_relation(&d);
        assert_eq!(g[&Relation::Depends].len(), 2);
        assert_eq!(g[&Relation::Conflicts], vec!["c"]);
    }
}
