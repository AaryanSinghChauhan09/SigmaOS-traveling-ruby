//! Ruby toolchain model: Gemfile/Gemfile.lock parsing, gemspec fields,
//! and a simplified dependency resolver (Bundler-inspired).
#![forbid(unsafe_code)]
use std::collections::BTreeMap;

/// A version requirement like `>= 1.2, < 2.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement(pub Vec<(String, String)>);

impl Requirement {
    /// Parse comma-separated constraints.
    pub fn parse(s: &str) -> Self {
        let mut parts = Vec::new();
        for chunk in s.split(',') {
            let chunk = chunk.trim();
            if chunk.is_empty() {
                continue;
            }
            if let Some(v) = chunk.strip_prefix(">=") {
                parts.push((">=".into(), v.trim().into()));
            } else if let Some(v) = chunk.strip_prefix("<=") {
                parts.push(("<=".into(), v.trim().into()));
            } else if let Some(v) = chunk.strip_prefix(">") {
                parts.push((">".into(), v.trim().into()));
            } else if let Some(v) = chunk.strip_prefix("<") {
                parts.push(("<".into(), v.trim().into()));
            } else if let Some(v) = chunk.strip_prefix("~>") {
                parts.push(("~>".into(), v.trim().into()));
            } else if let Some(v) = chunk.strip_prefix("=") {
                parts.push(("=".into(), v.trim().into()));
            } else if let Some(v) = chunk.strip_prefix("!=") {
                parts.push(("!=".into(), v.trim().into()));
            } else {
                parts.push(("=".into(), chunk.to_string()));
            }
        }
        Self(parts)
    }

    /// Whether a concrete version satisfies this requirement.
    pub fn satisfied_by(&self, version: &str) -> bool {
        let v = Version::parse(version);
        self.0.iter().all(|(op, req)| {
            let r =
                Version::parse(req.trim_start_matches(|c| {
                    c == '~' || c == '>' || c == '<' || c == '=' || c == '!'
                }));
            let ord = v.cmp(&r);
            match op.as_str() {
                ">=" => ord.is_ge(),
                "<=" => ord.is_le(),
                ">" => ord.is_gt(),
                "<" => ord.is_lt(),
                "=" => ord.is_eq(),
                "!=" => !ord.is_eq(),
                "~>" => {
                    // pessimistic: >= req, < next bump of last-but-one segment
                    if ord.is_lt() {
                        return false;
                    }
                    let mut parts: Vec<u64> =
                        req.split('.').filter_map(|p| p.parse().ok()).collect();
                    if parts.len() >= 2 {
                        parts.pop();
                        if let Some(last) = parts.last_mut() {
                            *last += 1;
                        }
                        v.cmp(&Version(parts)).is_lt()
                    } else {
                        true
                    }
                }
                _ => true,
            }
        })
    }
}

/// Dotted-numeric version for comparisons.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub Vec<u64>);

impl Version {
    /// Parse `1.2.3` (suffixes like `-rc1` truncated at first non-digit segment).
    pub fn parse(s: &str) -> Self {
        let s = s.trim();
        let core = s
            .split(|c: char| c == '-' || c == '+' || c.is_ascii_alphabetic())
            .next()
            .unwrap_or("");
        Self(
            core.split('.')
                .filter_map(|p| p.parse::<u64>().ok())
                .collect(),
        )
    }
}

/// A Gemfile dependency line.
#[derive(Debug, Clone, PartialEq)]
pub struct Dependency {
    pub name: String,
    pub requirement: Requirement,
    /// Source group (`:group => :development` etc).
    pub group: Option<String>,
    /// Optional path/git source.
    pub source: Option<Source>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Git {
        url: String,
        refspec: Option<String>,
    },
    Path {
        path: String,
    },
    Rubygems,
}

/// Parse one Gemfile DSL line into a dependency (simple subset).
/// Handles: `gem 'name'`, `gem 'name', '~> 1.2'`,
/// `gem 'name', git: 'url'`, `gem 'name', path: 'dir'`,
/// group: `:development` / group: [:a, :b].
pub fn parse_gemfile_line(line: &str) -> Option<Dependency> {
    let line = line.trim();
    if !line.starts_with("gem ") && !line.starts_with("gem(") {
        return None;
    }
    let inner = line
        .trim_start_matches("gem")
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim_end_matches(';')
        .trim_end_matches(',');
    // split top-level commas respecting quotes/brackets
    let args = split_args(inner);
    if args.is_empty() {
        return None;
    }
    let name = unquote(&args[0])?;
    let mut req_parts = Vec::new();
    let mut source = None;
    let mut group = None;
    for arg in &args[1..] {
        let arg = arg.trim();
        if arg.is_empty() {
            continue;
        }
        if let Some(rest) = arg.strip_prefix("git:") {
            let url = unquote(rest.trim())?;
            source = Some(Source::Git { url, refspec: None });
        } else if let Some(rest) = arg.strip_prefix("path:") {
            source = Some(Source::Path {
                path: unquote(rest.trim())?,
            });
        } else if let Some(rest) = arg.strip_prefix("group:") {
            let g =
                unquote(rest.trim()).unwrap_or_else(|| rest.trim().trim_matches(':').to_string());
            group = Some(g);
        } else if arg.starts_with(':') {
            // bare symbol inside group list — skip
        } else if arg.starts_with('[') || arg.starts_with(']') || arg == "," {
            // group: [:a, :b] fragments handled by group: prefix above;
            // bare list elements ignored
        } else if arg.starts_with("require:")
            || arg.starts_with("branch:")
            || arg.starts_with("tag:")
            || arg.starts_with("ref:")
        {
            // modifiers — tag/ref could enrich git source, keep simple
        } else {
            req_parts.push(unquote(arg).unwrap_or_else(|| arg.to_string()));
        }
    }
    let req = Requirement::parse(&req_parts.join(", "));
    if source.is_none() {
        source = Some(Source::Rubygems);
    }
    Some(Dependency {
        name,
        requirement: req,
        group,
        source,
    })
}

fn unquote(s: &str) -> Option<String> {
    let s = s.trim();
    let s = s.strip_prefix('\'').or_else(|| s.strip_prefix('"'))?;
    let s = s.strip_suffix('\'').or_else(|| s.strip_suffix('"'))?;
    Some(s.to_string())
}

/// Split a Gemfile arg list on top-level commas.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let mut in_str: Option<char> = None;
    for c in s.chars() {
        match in_str {
            Some(q) => {
                cur.push(c);
                if c == q {
                    in_str = None;
                }
            }
            None => match c {
                '\'' | '"' => {
                    in_str = Some(c);
                    cur.push(c);
                }
                '[' | '(' | '{' => {
                    depth += 1;
                    cur.push(c);
                }
                ']' | ')' | '}' => {
                    depth -= 1;
                    cur.push(c);
                }
                ',' if depth == 0 => {
                    out.push(cur.trim().to_string());
                    cur.clear();
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Parse a whole Gemfile → dependencies (skips comments, source lines,
/// groups blocks, `ruby`/`source`/`gemspec` directives).
pub fn parse_gemfile(text: &str) -> Vec<Dependency> {
    let mut deps = Vec::new();
    let mut in_group_block = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("group ") && line.contains("do") {
            in_group_block = true;
            continue;
        }
        if line == "end" && in_group_block {
            in_group_block = false;
            continue;
        }
        if let Some(dep) = parse_gemfile_line(line) {
            let mut dep = dep;
            if in_group_block && dep.group.is_none() {
                dep.group = Some("default-block".into());
            }
            deps.push(dep);
        }
    }
    deps
}

/// Parse `Gemfile.lock` GEM section specs into name→versions map.
pub fn parse_lock_specs(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut specs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut in_specs = false;
    for line in text.lines() {
        let line = line.trim_end();
        if line.starts_with("GEM") {
            in_specs = true;
            continue;
        }
        if in_specs && !line.starts_with(' ') && !line.is_empty() {
            break; // left GEM section
        }
        if in_specs {
            let t = line.trim();
            // spec lines look like: "    name (1.2.3)" or "      dep (~> 1.0)"
            if t.starts_with('(') || t.is_empty() {
                continue;
            }
            let mut parts = t.splitn(2, ' ');
            if let (Some(n), Some(rest)) = (parts.next(), parts.next()) {
                let n = n.trim();
                if n.is_empty() || n.contains('~') || n.contains('<') || n.contains('>') {
                    continue;
                }
                if let Some(ver) = rest
                    .trim()
                    .strip_prefix('(')
                    .and_then(|r| r.strip_suffix(')'))
                {
                    if !ver.is_empty() && ver.chars().next().unwrap().is_ascii_digit() {
                        specs
                            .entry(n.to_string())
                            .or_default()
                            .push(ver.to_string());
                    }
                }
            }
        }
    }
    specs
}

/// Minimal resolver: pick the highest available version satisfying all
/// constraints for a dependency list (no transitive resolution).
pub fn resolve(
    deps: &[Dependency],
    available: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, String>, String> {
    let mut resolved = BTreeMap::new();
    for dep in deps {
        let versions = available
            .get(&dep.name)
            .ok_or_else(|| format!("no versions for {}", dep.name))?;
        let best = versions
            .iter()
            .filter(|v| dep.requirement.satisfied_by(v))
            .max_by(|a, b| Version::parse(a).cmp(&Version::parse(b)))
            .ok_or_else(|| format!("no version of {} satisfies {:?}", dep.name, dep.requirement))?;
        resolved.insert(dep.name.clone(), best.clone());
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requirement_ops() {
        let r = Requirement::parse(">= 1.2, < 2.0");
        assert!(r.satisfied_by("1.5"));
        assert!(r.satisfied_by("1.2"));
        assert!(!r.satisfied_by("2.0"));
        assert!(!r.satisfied_by("1.1"));
        let p = Requirement::parse("~> 1.2");
        assert!(p.satisfied_by("1.9"));
        assert!(!p.satisfied_by("2.0"));
    }

    #[test]
    fn parses_gemfile_lines() {
        let d = parse_gemfile_line("gem 'rails', '~> 7.0'").unwrap();
        assert_eq!(d.name, "rails");
        assert!(d.requirement.satisfied_by("7.0.4"));
        let g = parse_gemfile_line("gem 'foo', git: 'https://x/y.git', branch: 'main'").unwrap();
        assert!(matches!(g.source, Some(Source::Git { .. })));
        assert!(parse_gemfile_line("source 'https://rubygems.org'").is_none());
    }

    #[test]
    fn parses_gemfile() {
        let text = "source 'https://rubygems.org'\ngem 'rake'\ngroup :development do\n  gem 'rspec'\nend\n";
        let deps = parse_gemfile(text);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[1].name, "rspec");
        assert_eq!(deps[1].group.as_deref(), Some("default-block"));
    }

    #[test]
    fn resolves_versions() {
        let deps = parse_gemfile("gem 'a', '>= 1.0'\ngem 'b', '~> 2.0'\n");
        let mut avail = BTreeMap::new();
        avail.insert("a".into(), vec!["0.9".into(), "1.0".into(), "1.5".into()]);
        avail.insert("b".into(), vec!["2.1".into(), "3.0".into()]);
        let r = resolve(&deps, &avail).unwrap();
        assert_eq!(r["a"], "1.5");
        assert_eq!(r["b"], "2.1");
        assert!(resolve(&parse_gemfile("gem 'c'\n"), &avail).is_err());
    }

    #[test]
    fn parses_lock_specs() {
        let lock = "GEM\n  remote: https://rubygems.org/\n  specs:\n    rake (13.0.6)\n    rails (7.0.4)\n      rake (>= 12.3)\n\nPLATFORMS\n";
        let specs = parse_lock_specs(lock);
        assert_eq!(specs["rake"], vec!["13.0.6"]);
        assert_eq!(specs["rails"], vec!["7.0.4"]);
    }
}
