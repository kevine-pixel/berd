//! Source patches Berd carries on top of a pinned managed ACP bridge.
//!
//! A patch is for a defect in the exact pinned bridge version that Berd cannot
//! work around from outside the bridge and that has no fixed upstream release
//! to bump to. Each one is tied to a single tool and version: bumping the pin
//! in [`managed_acp_tools::MANAGED_TOOLS`] fails a unit test here until the
//! patch is re-checked against the new version and either re-anchored or
//! deleted.
//!
//! Patches are applied to the staged install, after its lockfile graph has
//! been verified and before it is promoted, so the live bridge is only ever
//! the unpatched previous install or the fully patched new one.

use std::path::Path;

#[cfg(test)]
use crate::services::managed_acp_tools;

/// One exact-text substitution. `find` must occur exactly once in the file.
#[derive(Debug)]
pub(crate) struct Replacement {
    pub find: &'static str,
    pub replace: &'static str,
}

#[derive(Debug)]
pub(crate) struct BridgePatch {
    /// Short name used in install output and logs.
    pub name: &'static str,
    /// [`managed_acp_tools::ManagedTool::id`] this patch belongs to.
    pub tool_id: &'static str,
    /// The only bridge version this patch has been checked against.
    pub version: &'static str,
    pub replacements: &'static [Replacement],
}

/// codex-acp generates a chat title by running one turn on a second,
/// ephemeral Codex thread after a session's first prompt. That thread starts
/// its own copy of every configured MCP server and the bridge never lets go
/// of it, so each session keeps two full sets of MCP server processes alive
/// for as long as the bridge runs. Unsubscribing from the thread once the
/// title turn settles lets the Codex app-server unload it and stop its
/// servers (observed within about a minute). Present in 1.10.0 and 2.13.0.
const CODEX_ACP_RELEASE_TITLE_THREAD: BridgePatch = BridgePatch {
    name: "release-title-thread",
    tool_id: "codex-acp",
    version: "2.13.0",
    replacements: &[
        Replacement {
            find: "    const turnResult = await this.client.runTurn({\n      threadId: epThread.id,\n",
            replace: "    let turnResult;\n    try {\n    turnResult = await this.client.runTurn({\n      threadId: epThread.id,\n",
        },
        Replacement {
            find: "      outputSchema: TITLE_OUTPUT_SCHEMA,\n      model: TITLE_MODEL\n    });\n",
            replace: "      outputSchema: TITLE_OUTPUT_SCHEMA,\n      model: TITLE_MODEL\n    });\n    } finally {\n      await this.client.threadUnsubscribe({ threadId: epThread.id }).catch(() => {});\n    }\n",
        },
    ],
};

pub(crate) const BRIDGE_PATCHES: &[BridgePatch] = &[CODEX_ACP_RELEASE_TITLE_THREAD];

/// Apply every patch registered for `tool_id` at `version` to the bridge
/// entrypoint, returning the names applied. A tool or version with no patches
/// is a no-op.
///
/// All-or-nothing per call: if any anchor is not found exactly once, or the
/// file cannot be read or replaced, the entrypoint is left byte-for-byte as it
/// was and the error says which patch did not fit. The caller treats that as
/// a warning rather than a failed install — an unpatched bridge still works,
/// it just keeps the defect the patch was for.
pub(crate) fn apply_bridge_patches(
    tool_id: &str,
    version: &str,
    entrypoint: &Path,
) -> Result<Vec<&'static str>, String> {
    let patches: Vec<&BridgePatch> = BRIDGE_PATCHES
        .iter()
        .filter(|patch| patch.tool_id == tool_id && patch.version == version)
        .collect();
    if patches.is_empty() {
        return Ok(Vec::new());
    }

    let original = std::fs::read_to_string(entrypoint)
        .map_err(|error| format!("read {}: {error}", entrypoint.display()))?;
    let mut patched = original.clone();
    let mut applied = Vec::with_capacity(patches.len());
    for patch in patches {
        for (index, replacement) in patch.replacements.iter().enumerate() {
            let occurrences = patched.matches(replacement.find).count();
            if occurrences != 1 {
                return Err(format!(
                    "patch {} does not fit {tool_id}@{version}: anchor {} found {occurrences} times, expected exactly 1",
                    patch.name,
                    index + 1
                ));
            }
            patched = patched.replacen(replacement.find, replacement.replace, 1);
        }
        applied.push(patch.name);
    }

    // Write beside the entrypoint and rename over it, so an interrupted write
    // cannot leave a truncated bridge behind.
    let mut temp_name = entrypoint.as_os_str().to_owned();
    temp_name.push(".berd-patch");
    let temp_path = std::path::PathBuf::from(temp_name);
    let write_result = std::fs::write(&temp_path, patched)
        .and_then(|()| {
            std::fs::metadata(entrypoint)
                .and_then(|meta| std::fs::set_permissions(&temp_path, meta.permissions()))
        })
        .and_then(|()| std::fs::rename(&temp_path, entrypoint));
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!("write {}: {error}", entrypoint.display()));
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title generator's body as it ships in codex-acp 2.13.0.
    const CODEX_ACP_TITLE_GENERATOR: &str = r#"  async generateAndPersist(userPromptText) {
    const { thread: epThread } = await this.client.threadStart({
      cwd: this.cwd,
      ephemeral: true
    });
    const turnResult = await this.client.runTurn({
      threadId: epThread.id,
      input: [{
        type: "text",
        text: `${SYSTEM_PROMPT}

User's first message:
${titleSource(userPromptText)}`,
        text_elements: []
      }],
      outputSchema: TITLE_OUTPUT_SCHEMA,
      model: TITLE_MODEL
    });
    const title = turnResult.turn.status === "completed" ? extractTitle(turnResult.turn) : null;
    if (title === null) throw new Error("Codex returned no usable session title");
    if (this.deferToExplicitTitle()) return;
    let echo = null;
    try {
      const written = await this.serializeTitleWrite(title, async () => {
        if (this.getSessionTitleSource() === "explicit") return false;
        echo = new Promise((resolve) => {
          this.renameEchoResolve = resolve;
        });
        await this.client.threadSetName({ threadId: this.mainThreadId, name: title });
        return true;
      });
      if (!written) this.droppedForExplicitTitle = true;
      if (echo !== null) await settledWithin(echo, RENAME_ECHO_TIMEOUT_MS);
    } finally {
      this.renameEchoResolve = null;
    }
  }
"#;

    fn entrypoint_with(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("index.js");
        std::fs::write(&path, contents).expect("write entrypoint");
        (dir, path)
    }

    #[test]
    fn every_patch_targets_the_currently_pinned_bridge_version() {
        for patch in BRIDGE_PATCHES {
            let tool = managed_acp_tools::MANAGED_TOOLS
                .iter()
                .find(|tool| tool.id == patch.tool_id)
                .unwrap_or_else(|| {
                    panic!("patch {} names unknown tool {}", patch.name, patch.tool_id)
                });
            assert_eq!(
                patch.version, tool.version,
                "patch {} was written for {}@{} but the pin is now {}: re-check the patch against the new version, then re-anchor or delete it",
                patch.name, tool.package, patch.version, tool.version
            );
        }
    }

    #[test]
    fn releases_the_title_thread_even_when_the_title_turn_fails() {
        let (_dir, path) = entrypoint_with(CODEX_ACP_TITLE_GENERATOR);

        let applied = apply_bridge_patches("codex-acp", "2.13.0", &path).expect("patch applies");

        assert_eq!(applied, vec!["release-title-thread"]);
        let patched = std::fs::read_to_string(&path).unwrap();
        let try_at = patched.find("    try {\n").expect("try block");
        let run_at = patched
            .find("turnResult = await this.client.runTurn({")
            .unwrap();
        let finally_at = patched.find("    } finally {\n").expect("finally block");
        let unsubscribe_at = patched
            .find("await this.client.threadUnsubscribe({ threadId: epThread.id }).catch(() => {});")
            .expect("unsubscribe call");
        let title_at = patched.find("    const title = ").expect("title is read");
        assert!(try_at < run_at && run_at < finally_at && finally_at < unsubscribe_at);
        assert!(
            unsubscribe_at < title_at,
            "the thread is released before the title is used"
        );
        assert!(patched.contains("    let turnResult;\n"));
        assert!(!path.with_file_name("index.js.berd-patch").exists());
    }

    #[test]
    fn leaves_other_tools_and_versions_untouched() {
        let (_dir, path) = entrypoint_with(CODEX_ACP_TITLE_GENERATOR);

        assert!(apply_bridge_patches("claude-acp", "2.13.0", &path)
            .unwrap()
            .is_empty());
        assert!(apply_bridge_patches("codex-acp", "2.13.1", &path)
            .unwrap()
            .is_empty());

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            CODEX_ACP_TITLE_GENERATOR
        );
    }

    #[test]
    fn a_missing_anchor_reports_the_patch_and_changes_nothing() {
        let contents = "console.log('a bridge without the title generator');\n";
        let (_dir, path) = entrypoint_with(contents);

        let error = apply_bridge_patches("codex-acp", "2.13.0", &path).unwrap_err();

        assert!(error.contains("release-title-thread"), "{error}");
        assert!(error.contains("found 0 times"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    }

    #[test]
    fn an_ambiguous_anchor_changes_nothing() {
        let contents = format!("{CODEX_ACP_TITLE_GENERATOR}{CODEX_ACP_TITLE_GENERATOR}");
        let (_dir, path) = entrypoint_with(&contents);

        let error = apply_bridge_patches("codex-acp", "2.13.0", &path).unwrap_err();

        assert!(error.contains("found 2 times"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    }

    #[test]
    fn a_second_application_is_refused_rather_than_doubled() {
        let (_dir, path) = entrypoint_with(CODEX_ACP_TITLE_GENERATOR);
        apply_bridge_patches("codex-acp", "2.13.0", &path).expect("first application");
        let once = std::fs::read_to_string(&path).unwrap();

        let error = apply_bridge_patches("codex-acp", "2.13.0", &path).unwrap_err();

        assert!(error.contains("found 0 times"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), once);
    }

    #[test]
    fn a_missing_entrypoint_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let error =
            apply_bridge_patches("codex-acp", "2.13.0", &dir.path().join("index.js")).unwrap_err();
        assert!(error.starts_with("read "), "{error}");
    }
}
