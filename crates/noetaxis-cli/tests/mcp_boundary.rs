//! The crate boundary of the MCP server ([ADR 0027], [ADR 0031]): the CLI,
//! which holds `noetaxis mcp`, never depends on `noetaxis-daemon`, and the
//! core and the protocol crate never depend on `rmcp`.
//!
//! The test reads the resolved dependency graph of the workspace from `cargo
//! metadata --format-version 1 --locked --all-features`, run with the cargo
//! that runs the test, and walks it from a package the way `cargo tree -e
//! normal,build` does: through its normal and build dependencies, and, where
//! a walk includes them, the dev-dependencies of that package alone, since
//! the dev-dependencies of a dependency are never built.
//! Every target platform counts, as with `cargo tree --target all`.
//! Each walk also asserts what it must reach, so it cannot pass on an empty
//! graph.
//!
//! [ADR 0027]: ../../../docs/decisions/0027-phase-5-crate-boundary.md
//! [ADR 0031]: ../../../docs/decisions/0031-mcp-server-placement-and-transport.md

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// The resolved dependency graph: each package ID's name, and its
/// dependencies with whether each is a dev-dependency only.
struct Graph {
    names: BTreeMap<String, String>,
    dependencies: BTreeMap<String, Vec<(String, bool)>>,
}

impl Graph {
    /// The graph `cargo metadata` resolves for the workspace.
    fn load() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let output = Command::new(env!("CARGO"))
            .args([
                "metadata",
                "--format-version",
                "1",
                "--locked",
                "--all-features",
            ])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
        let names = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|package| {
                (
                    package["id"].as_str().unwrap().to_owned(),
                    package["name"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let dependencies = metadata["resolve"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| {
                let dependencies = node["deps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|dependency| {
                        let kinds = dependency["dep_kinds"].as_array().unwrap();
                        assert!(!kinds.is_empty(), "{dependency}");
                        // A null kind is a normal dependency.
                        let dev_only = kinds.iter().all(|kind| kind["kind"] == "dev");
                        (dependency["pkg"].as_str().unwrap().to_owned(), dev_only)
                    })
                    .collect();
                (node["id"].as_str().unwrap().to_owned(), dependencies)
            })
            .collect();
        Self {
            names,
            dependencies,
        }
    }

    /// The ID of the workspace package `name`.
    fn id(&self, name: &str) -> &str {
        let ids: Vec<&str> = self
            .names
            .iter()
            .filter(|(id, package)| *package == name && id.starts_with("path+"))
            .map(|(id, _)| id.as_str())
            .collect();
        let [id] = ids.as_slice() else {
            panic!("expected one workspace package {name}: {ids:?}");
        };
        id
    }

    /// The names of every package `name` reaches through normal and build
    /// dependencies, and through its own dev-dependencies when `dev`.
    fn reached(&self, name: &str, dev: bool) -> BTreeSet<String> {
        let start = self.id(name);
        let mut seen = BTreeSet::from([start.to_owned()]);
        let mut pending = vec![(start.to_owned(), dev)];
        while let Some((id, with_dev)) = pending.pop() {
            for (dependency, dev_only) in &self.dependencies[&id] {
                if (*dev_only && !with_dev) || !seen.insert(dependency.clone()) {
                    continue;
                }
                pending.push((dependency.clone(), false));
            }
        }
        seen.remove(start);
        seen.iter().map(|id| self.names[id].clone()).collect()
    }
}

#[test]
fn the_cli_reaches_rmcp_and_never_the_daemon() {
    let graph = Graph::load();
    let reached = graph.reached("noetaxis-cli", false);
    assert!(
        !reached.contains("noetaxis-daemon"),
        "noetaxis-cli depends on noetaxis-daemon"
    );
    // Not vacuous: the walk sees the MCP SDK and the protocol crate.
    for package in ["rmcp", "noetaxis-protocol", "noetaxis-core"] {
        assert!(reached.contains(package), "{package}: {reached:?}");
    }
}

#[test]
fn the_core_and_the_protocol_crate_never_reach_rmcp() {
    let graph = Graph::load();
    for crate_name in ["noetaxis-core", "noetaxis-protocol"] {
        let reached = graph.reached(crate_name, true);
        assert!(
            !reached.contains("rmcp"),
            "{crate_name} depends on rmcp: {reached:?}"
        );
        // Not vacuous: the walk sees what each crate does depend on.
        assert!(reached.contains("serde"), "{crate_name}: {reached:?}");
    }
    assert!(
        graph.reached("noetaxis-core", true).contains("rusqlite"),
        "the core's optional dependencies are not in the graph"
    );
}
