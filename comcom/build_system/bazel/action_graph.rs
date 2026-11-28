//! Turning the output of `bazel aquery --output=jsonproto` into compile
//! commands.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

use db::Entry;
use serde::Deserialize;

/// The fields of Bazel's `ActionGraphContainer` read here.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ActionGraph {
  #[serde(default)]
  actions: Vec<Action>,
  #[serde(default)]
  configuration: Vec<Configuration>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Action {
  configuration_id: u32,
  arguments: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Configuration {
  id: u32,
  #[serde(default)]
  is_tool: bool,
}

impl ActionGraph {
  /// One entry per file compiled outside other repositories, run from
  /// `root` (the workspace root, through its `bazel-out` and `external`
  /// links). With `parse_headers` enabled, headers are compiled too.
  pub(super) fn compile_commands(self, root: &Path) -> Vec<Entry> {
    let tools: HashSet<u32> = self
      .configuration
      .iter()
      .filter(|c| c.is_tool)
      .map(|c| c.id)
      .collect();
    // Sort target configurations first (`isTool(false) < isTool(true)`), so a
    // file compiled for both keeps its target command. Exec-only files still
    // get one.
    let mut actions = self.actions;
    actions.sort_by_key(|a| {
      (tools.contains(&a.configuration_id), a.configuration_id)
    });

    let mut files = BTreeMap::new();
    for action in actions {
      let Some(file) = compiled_file(&action.arguments) else {
        continue;
      };
      if !is_external(&file) {
        files.entry(file).or_insert(action.arguments);
      }
    }
    files
      .into_iter()
      .map(|(file, arguments)| Entry {
        directory: root.to_path_buf(),
        file,
        arguments,
        output: None,
      })
      .collect()
  }
}

/// The argument before the last `-o`, past any `-S` or `-E`.
///
/// The toolchain emits its input flags, `-c <file>` or a bare header, right
/// before its output flags. Copts come earlier, so a stray `-o` among them
/// cannot be the last.
fn compiled_file(arguments: &[String]) -> Option<PathBuf> {
  let o = arguments.iter().rposition(|a| a == "-o")?;
  let file = arguments[..o]
    .iter()
    .rev()
    .find(|a| *a != "-S" && *a != "-E")?;
  (!file.starts_with('-')).then(|| PathBuf::from(file))
}

/// Whether `path` belongs to another repository, as written or as generated
/// under `bazel-out/<configuration>/bin/`.
fn is_external(path: &Path) -> bool {
  let mut components = path.components();
  if path.starts_with("bazel-out") {
    components.nth(2);
  }
  components.as_path().starts_with("external")
}

#[cfg(test)]
mod tests {
  use super::*;

  fn action(configuration_id: u32, arguments: &[&str]) -> Action {
    Action {
      configuration_id,
      arguments: arguments.iter().map(|a| a.to_string()).collect(),
    }
  }

  /// Configuration 2 is the exec configuration.
  fn graph(actions: Vec<Action>) -> ActionGraph {
    ActionGraph {
      actions,
      configuration: vec![
        Configuration { id: 1, is_tool: false },
        Configuration { id: 2, is_tool: true },
      ],
    }
  }

  fn files(entries: &[Entry]) -> Vec<&Path> {
    entries.iter().map(|e| e.file.as_path()).collect()
  }

  #[test]
  fn parses_jsonproto() {
    let graph: ActionGraph = serde_json::from_str(
      r#"{
        "actions": [{
          "targetId": 1,
          "configurationId": 1,
          "mnemonic": "CppCompile",
          "arguments": ["cc", "-c", "a.cc", "-o", "a.o"]
        }],
        "configuration": [{"id": 1, "mnemonic": "k8-fastbuild"}]
      }"#,
    )
    .unwrap();
    assert_eq!(
      graph.compile_commands(Path::new("/w")),
      [Entry {
        directory: "/w".into(),
        file: "a.cc".into(),
        arguments: vec![
          "cc".into(),
          "-c".into(),
          "a.cc".into(),
          "-o".into(),
          "a.o".into()
        ],
        output: None,
      }]
    );
  }

  #[test]
  fn empty_query_has_no_fields() {
    let graph: ActionGraph = serde_json::from_str("{}").unwrap();
    assert!(graph.compile_commands(Path::new("/w")).is_empty());
  }

  #[test]
  fn sources_and_parsed_headers_get_entries() {
    let graph = graph(vec![
      action(1, &["cc", "-c", "a.cc", "-o", "a.o"]),
      action(
        1,
        &["cc", "-xc++-header", "-fsyntax-only", "a.h", "-o", "a.h.processed"],
      ),
    ]);
    assert_eq!(
      files(&graph.compile_commands(Path::new("/w"))),
      [Path::new("a.cc"), Path::new("a.h")]
    );
  }

  #[test]
  fn compiled_file_precedes_the_last_output_flag() {
    let file = |arguments: &[&str]| {
      let arguments: Vec<String> =
        arguments.iter().map(|a| a.to_string()).collect();
      compiled_file(&arguments)
    };
    assert_eq!(
      file(&["cc", "-c", "a.cc", "-o", "a.o"]).as_deref(),
      Some(Path::new("a.cc"))
    );
    assert_eq!(
      file(&["cc", "-c", "a.cc", "-S", "-o", "a.s"]).as_deref(),
      Some(Path::new("a.cc"))
    );
    assert_eq!(
      file(&["cc", "-c", "a.cc", "-E", "-o", "a.ii"]).as_deref(),
      Some(Path::new("a.cc"))
    );
    // Copts precede the toolchain's input and output flags.
    assert_eq!(
      file(&["cc", "-o", "x", "-c", "-c", "a.cc", "-o", "a.o"]).as_deref(),
      Some(Path::new("a.cc"))
    );
    assert_eq!(file(&["cc", "-c", "a.cc", "-Wall", "-o", "a.o"]), None);
    assert_eq!(file(&["cc", "-c", "a.cc"]), None);
  }

  #[test]
  fn target_configuration_wins_and_exec_only_files_remain() {
    let graph = graph(vec![
      action(2, &["exec", "-c", "a.cc", "-o", "x.o"]),
      action(1, &["target", "-c", "a.cc", "-o", "x.o"]),
      action(2, &["exec", "-c", "tool.cc", "-o", "x.o"]),
    ]);
    let entries = graph.compile_commands(Path::new("/w"));
    let compiler = |file: &str| {
      let entry = entries.iter().find(|e| e.file == Path::new(file));
      entry.unwrap().arguments[0].as_str()
    };
    assert_eq!(compiler("a.cc"), "target");
    assert_eq!(compiler("tool.cc"), "exec");
  }

  #[test]
  fn other_repositories_are_dropped() {
    let graph = graph(vec![
      action(1, &["cc", "-c", "external/r/x.cc", "-o", "x.o"]),
      action(
        1,
        &["cc", "-c", "bazel-out/k8-opt/bin/external/r/gen.cc", "-o", "x.o"],
      ),
      action(1, &["cc", "-c", "bazel-out/k8-opt/bin/a/gen.cc", "-o", "x.o"]),
      // Only a whole leading component names another repository.
      action(1, &["cc", "-c", "externals/y.cc", "-o", "x.o"]),
    ]);
    assert_eq!(
      files(&graph.compile_commands(Path::new("/w"))),
      [Path::new("bazel-out/k8-opt/bin/a/gen.cc"), Path::new("externals/y.cc")]
    );
  }
}
