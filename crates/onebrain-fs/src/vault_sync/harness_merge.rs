//! Step 6 · merge `@`-import lines from the extracted harness files into the
//! vault's. Port of Bun's `mergeHarnessFiles` / `mergeHarnessFile`.
//!
//! Algorithm:
//!   1. For each of `CLAUDE.md` / `GEMINI.md` / `AGENTS.md`:
//!      a. If source absent — return 0 (nothing to do).
//!      b. If vault file absent — write source verbatim; return count of `@`-lines in source.
//!      c. Collect `@`-lines from source not already present in vault.
//!      d. If none — return 0.
//!      e. Insert them before the LAST `@`-line in vault. If vault has no `@`-line, append `["", ...newImports]` to the end.
//!   2. `AGENTS.md` only, before (c): bring the OneBrain startup block up to date.
//!      The text between the two markers belongs to OneBrain; it is replaced, or
//!      added at the top when the vault has none. Codex does not expand `@`-lines,
//!      so without this block it never loads the vault's instructions or memory.
//!      Damaged markers or a symlinked file are left alone, with a warning.
//!      The release's block must not hold lines that start with `@`: step (e)
//!      would treat them as the vault's own imports.
//!   3. Return total imports added across all three files.
//!
//! Splits text on `\n` (LF only) — Bun's `.split('\n')` doesn't normalize CRLF;
//! we mirror that exactly to avoid silent reformatting of mixed-line-ending files.

use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::ops::Range;
use std::path::Path;

const STARTUP_BEGIN: &str = "<!-- onebrain:startup:begin -->";
const STARTUP_END: &str = "<!-- onebrain:startup:end -->";

const BLOCK_UPDATED: &str =
    "✓ vault-sync: updated the OneBrain startup block in AGENTS.md (your own text is unchanged)";

/// The three harness files vault-sync merges.
pub const HARNESS_FILES: [&str; 3] = ["CLAUDE.md", "GEMINI.md", "AGENTS.md"];

/// Merge a single harness file. Returns count of new `@`-import lines added;
/// a startup-block change is not counted.
pub fn merge_harness_file(
    extracted_dir: &Path,
    vault_root: &Path,
    filename: &str,
) -> std::io::Result<u64> {
    let src_path = extracted_dir.join(filename);
    let dest_path = vault_root.join(filename);

    let repo_text = match fs::read_to_string(&src_path) {
        Ok(t) => t,
        Err(_) => return Ok(0), // Source not in tarball — nothing to do
    };

    // A linked AGENTS.md may be shared with other folders: never write to it.
    if filename == "AGENTS.md" && dest_path.is_symlink() {
        let current = fs::read_to_string(&dest_path).unwrap_or_default();
        if sync_startup_block(&repo_text, &current) != Ok(None) {
            eprintln!(
                "⚠ vault-sync: AGENTS.md is a symlink, so its startup block was not updated; \
                 Codex may start without this vault's memory\n\
                 💡 replace the link with a regular file, then run `onebrain plugin update` again"
            );
        }
        return Ok(0);
    }

    let mut vault_text = match fs::read_to_string(&dest_path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Vault copy doesn't exist — write repo version verbatim.
            fs::write(&dest_path, &repo_text)?;
            return Ok(count_at_lines(&repo_text));
        }
        // Unreadable (permissions, not UTF-8): never overwrite the user's file.
        Err(e) => return Err(e),
    };

    let mut block_changed = false;
    if filename == "AGENTS.md" {
        match sync_startup_block(&repo_text, &vault_text) {
            Ok(None) => {}
            Ok(Some(updated)) => {
                vault_text = updated;
                block_changed = true;
            }
            Err(DamagedMarkers) => eprintln!(
                "⚠ vault-sync: AGENTS.md startup block not updated: its markers are damaged\n\
                 💡 keep one `{STARTUP_BEGIN}` line and one `{STARTUP_END}` line after it, both \
                 without indentation, or delete them all, then run `onebrain plugin update` again"
            ),
        }
    }

    // Build set of trimmed @-lines already in vault.
    let vault_at_set: HashSet<&str> = vault_text
        .split('\n')
        .filter(|l| l.starts_with('@'))
        .map(|l| l.trim())
        .collect();

    // Collect new imports from repo. trimEnd matches Bun's `.map(l => l.trimEnd())`.
    let new_imports: Vec<String> = repo_text
        .split('\n')
        .filter(|l| l.starts_with('@') && !vault_at_set.contains(l.trim()))
        .map(|l| l.trim_end().to_string())
        .collect();

    if new_imports.is_empty() {
        if block_changed {
            replace_file(&dest_path, &vault_text)?;
            eprintln!("{BLOCK_UPDATED}");
        }
        return Ok(0);
    }

    // Insert before the LAST @-line in vault (preserves structural ordering),
    // or append after a blank line if no prior @-line exists.
    let mut vault_lines: Vec<String> = vault_text.split('\n').map(String::from).collect();
    let last_at_idx = vault_lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.starts_with('@'))
        .map(|(i, _)| i)
        .next_back();

    match last_at_idx {
        Some(i) => {
            // splice(i, 0, ...newImports) — insert before vault_lines[i].
            for (offset, imp) in new_imports.iter().enumerate() {
                vault_lines.insert(i + offset, imp.clone());
            }
        }
        None => {
            vault_lines.push(String::new());
            for imp in &new_imports {
                vault_lines.push(imp.clone());
            }
        }
    }

    let merged = vault_lines.join("\n");
    replace_file(&dest_path, &merged)?;
    if block_changed {
        eprintln!("{BLOCK_UPDATED}");
    }
    Ok(new_imports.len() as u64)
}

/// Merge all three harness files. Returns total imports added.
pub fn merge_harness_files(extracted_dir: &Path, vault_root: &Path) -> std::io::Result<u64> {
    let mut total: u64 = 0;
    for filename in HARNESS_FILES {
        total += merge_harness_file(extracted_dir, vault_root, filename)?;
    }
    Ok(total)
}

/// The startup markers are unpaired, repeated or out of order.
#[derive(Debug, PartialEq)]
struct DamagedMarkers;

/// The vault text with the repo's startup block in it, or `None` when nothing
/// has to change.
fn sync_startup_block(repo: &str, vault: &str) -> Result<Option<String>, DamagedMarkers> {
    // A release with no usable block has nothing to offer.
    let Ok(Some(range)) = startup_block_range(repo) else {
        return Ok(None);
    };
    let eol = if vault.contains("\r\n") { "\r\n" } else { "\n" };
    let block = repo[range].replace("\r\n", "\n").replace('\n', eol);
    let updated = match startup_block_range(vault)? {
        Some(old) => format!("{}{block}{}", &vault[..old.start], &vault[old.end..]),
        None => {
            // A byte-order mark is only valid as the first character.
            let (bom, body) = match vault.strip_prefix('\u{feff}') {
                Some(body) => ("\u{feff}", body),
                None => ("", vault),
            };
            format!("{bom}{block}{eol}{eol}{body}")
        }
    };
    Ok((updated != vault).then_some(updated))
}

/// Byte range from the begin marker through the end marker. A marker counts only
/// when it is alone on its line and outside a fenced code block, so prose and
/// examples are ignored. An indented marker is ambiguous, so it counts as damage.
fn startup_block_range(text: &str) -> Result<Option<Range<usize>>, DamagedMarkers> {
    let (mut begins, mut ends) = (Vec::new(), Vec::new());
    // The open fence, and whether it sits in a list item or quote.
    let mut fence: Option<(&str, bool)> = None;
    let mut offset = 0;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_start_matches('\u{feff}');
        let start = offset + (raw.len() - line.len());
        offset += raw.len();
        let line = line.trim_end();
        let body = line.trim_start();
        // Four spaces or a tab make a line plain code: it cannot open or close a fence.
        let indent = &line[..line.len() - body.len()];
        let can_fence = indent.len() <= 3 && !indent.contains('\t');
        let inner = strip_containers(body);
        if let Some((open, nested)) = fence {
            // Closed by at least as many of the same character, and nothing else.
            let close = if nested { inner } else { body };
            if (can_fence || nested)
                && close.starts_with(open)
                && close.trim_start_matches(&open[..1]).is_empty()
            {
                fence = None;
            }
            continue;
        }
        let nested = inner.len() != body.len();
        if can_fence || nested {
            fence = opening_fence(inner).map(|run| (run, nested));
        }
        match body {
            STARTUP_BEGIN | STARTUP_END if body.len() != line.len() => return Err(DamagedMarkers),
            STARTUP_BEGIN => begins.push(start),
            STARTUP_END => ends.push(start + STARTUP_END.len()),
            _ => {}
        }
    }
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([begin], [end]) if begin < end => Ok(Some(*begin..*end)),
        _ => Err(DamagedMarkers),
    }
}

/// A line without its leading list markers and quote signs (`- `, `1. `, `> `).
fn strip_containers(mut line: &str) -> &str {
    loop {
        let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
        let rest = if let Some(rest) = line.strip_prefix('>') {
            rest
        } else {
            let marker = if digits.len() == line.len() {
                line.strip_prefix(['-', '*', '+'])
            } else {
                digits.strip_prefix(['.', ')'])
            };
            match marker {
                Some(rest) if rest.starts_with([' ', '\t']) => rest,
                _ => return line,
            }
        };
        line = rest.trim_start();
    }
}

/// The run of backticks or tildes that opens a fenced code block, if any.
fn opening_fence(line: &str) -> Option<&str> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = line.trim_start_matches(mark);
    let run = &line[..line.len() - info.len()];
    // "```x```" on one line is inline code, not a fence.
    (run.len() >= 3 && !(mark == '`' && info.contains('`'))).then_some(run)
}

/// Replace a user's file so that a failed write cannot truncate it. A symlink is
/// written through, as before.
fn replace_file(path: &Path, text: &str) -> std::io::Result<()> {
    if path.is_symlink() {
        return fs::write(path, text);
    }
    // A rename would succeed on a read-only file; keep refusing it.
    fs::OpenOptions::new().write(true).open(path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    fs::set_permissions(tmp.path(), fs::metadata(path)?.permissions())?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn count_at_lines(text: &str) -> u64 {
    text.split('\n').filter(|l| l.starts_with('@')).count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write(p: &Path, s: &str) {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, s).unwrap();
    }

    #[test]
    fn new_import_inserted_before_last_at_line() {
        let dir = tempdir().unwrap();
        let ext = dir.path().join("ext");
        let vault = dir.path().join("vault");
        write(
            &vault.join("CLAUDE.md"),
            "# My Config\n\n@.claude/plugins/onebrain/INSTRUCTIONS.md\n",
        );
        write(
            &ext.join("CLAUDE.md"),
            "@.claude/plugins/onebrain/INSTRUCTIONS.md\n@.claude/plugins/onebrain/NEW.md\n",
        );
        let added = merge_harness_file(&ext, &vault, "CLAUDE.md").unwrap();
        assert!(added >= 1);
        let merged = fs::read_to_string(vault.join("CLAUDE.md")).unwrap();
        assert!(merged.contains("@.claude/plugins/onebrain/NEW.md"));
        assert!(merged.contains("# My Config"));
        // No dup of existing import
        let count = merged
            .matches("@.claude/plugins/onebrain/INSTRUCTIONS.md")
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn duplicate_imports_not_reinjected() {
        let dir = tempdir().unwrap();
        let ext = dir.path().join("ext");
        let vault = dir.path().join("vault");
        let existing = "@.claude/plugins/onebrain/INSTRUCTIONS.md\n";
        write(&vault.join("CLAUDE.md"), existing);
        write(&ext.join("CLAUDE.md"), existing);
        let added = merge_harness_file(&ext, &vault, "CLAUDE.md").unwrap();
        assert_eq!(added, 0);
    }

    #[test]
    fn missing_vault_file_writes_repo_version_and_counts_imports() {
        let dir = tempdir().unwrap();
        let ext = dir.path().join("ext");
        let vault = dir.path().join("vault");
        fs::create_dir_all(&vault).unwrap();
        write(
            &ext.join("CLAUDE.md"),
            "@.claude/plugins/onebrain/A.md\n@.claude/plugins/onebrain/B.md\n",
        );
        let added = merge_harness_file(&ext, &vault, "CLAUDE.md").unwrap();
        assert_eq!(added, 2);
        let written = fs::read_to_string(vault.join("CLAUDE.md")).unwrap();
        assert!(written.contains("A.md"));
        assert!(written.contains("B.md"));
    }

    #[test]
    fn vault_with_no_at_line_appends_after_blank() {
        let dir = tempdir().unwrap();
        let ext = dir.path().join("ext");
        let vault = dir.path().join("vault");
        write(&vault.join("CLAUDE.md"), "# Just text\n");
        write(&ext.join("CLAUDE.md"), "@.claude/plugins/onebrain/X.md\n");
        let added = merge_harness_file(&ext, &vault, "CLAUDE.md").unwrap();
        assert_eq!(added, 1);
        let merged = fs::read_to_string(vault.join("CLAUDE.md")).unwrap();
        assert!(merged.contains("# Just text"));
        assert!(merged.contains("@.claude/plugins/onebrain/X.md"));
    }

    #[test]
    fn merge_three_files_sums_correctly() {
        let dir = tempdir().unwrap();
        let ext = dir.path().join("ext");
        let vault = dir.path().join("vault");
        for f in HARNESS_FILES {
            write(&ext.join(f), "@x\n@y\n");
        }
        // vault has nothing → each file creates a fresh write counting 2.
        fs::create_dir_all(&vault).unwrap();
        let total = merge_harness_files(&ext, &vault).unwrap();
        assert_eq!(total, 6);
    }

    fn agents(contract: &str, rest: &str) -> String {
        format!("{STARTUP_BEGIN}\n{contract}\n{STARTUP_END}\n{rest}")
    }

    /// Merge `source` into a vault holding `before`; return (added, file after).
    fn merge_agents(source: &str, before: &str) -> (u64, String) {
        let dir = tempdir().unwrap();
        let (ext, vault) = (dir.path().join("ext"), dir.path().join("vault"));
        write(&ext.join("AGENTS.md"), source);
        write(&vault.join("AGENTS.md"), before);
        let added = merge_harness_file(&ext, &vault, "AGENTS.md").unwrap();
        (added, fs::read_to_string(vault.join("AGENTS.md")).unwrap())
    }

    #[test]
    fn agents_without_a_block_gets_it_at_the_top_and_keeps_the_rest() {
        let legacy = "# My rules\n\n@a.md\ntrailing spaces  \n";
        let source = agents("read memory first", "@a.md\n");
        let (added, after) = merge_agents(&source, legacy);
        assert_eq!(added, 0);
        assert_eq!(
            after,
            format!("{STARTUP_BEGIN}\nread memory first\n{STARTUP_END}\n\n{legacy}")
        );
        assert_eq!(merge_agents(&source, &after), (0, after.clone()));
    }

    #[test]
    fn agents_block_is_replaced_and_user_text_around_it_is_kept() {
        let source = agents("new", "@a.md\n");
        let before = format!("# Before  \n{}# After\n", agents("old", "@a.md\n"));
        let (added, after) = merge_agents(&source, &before);
        assert_eq!(added, 0);
        assert_eq!(after, before.replace("old", "new"));
    }

    #[test]
    fn agents_new_imports_are_still_added_with_the_block() {
        let source = agents("new", "@a.md\n@b.md\n");
        let (added, after) = merge_agents(&source, "# Mine\n@a.md\n");
        assert_eq!(added, 1);
        assert_eq!(
            after,
            format!("{STARTUP_BEGIN}\nnew\n{STARTUP_END}\n\n# Mine\n@b.md\n@a.md\n")
        );
    }

    #[test]
    fn agents_block_follows_the_vault_line_endings_and_bom() {
        let source = agents("new", "@a.md\n");
        let (_, after) = merge_agents(&source, "\u{feff}# Mine\r\n@a.md\r\n");
        assert_eq!(
            after,
            format!("\u{feff}{STARTUP_BEGIN}\r\nnew\r\n{STARTUP_END}\r\n\r\n# Mine\r\n@a.md\r\n")
        );
        assert_eq!(merge_agents(&source, &after), (0, after.clone()));
    }

    #[test]
    fn agents_with_damaged_markers_is_left_alone() {
        let source = agents("new", "@a.md\n");
        for before in [
            format!("{STARTUP_BEGIN}\nno end\n@a.md\n"),
            format!("{STARTUP_END}\nno begin\n@a.md\n"),
            format!("{STARTUP_END}\nswapped\n{STARTUP_BEGIN}\n@a.md\n"),
            format!("{0}{0}@a.md\n", agents("twice", "")),
            format!("  {STARTUP_BEGIN}\n  indented\n  {STARTUP_END}\n@a.md\n"),
            format!(
                "{STARTUP_BEGIN}\none\n  {STARTUP_END}\nMy notes.\n  {STARTUP_BEGIN}\ntwo\n{STARTUP_END}\n@a.md\n"
            ),
        ] {
            assert_eq!(merge_agents(&source, &before), (0, before.clone()));
        }
    }

    #[test]
    fn agents_prose_that_quotes_a_marker_is_not_a_block() {
        let before = format!("Do not edit `{STARTUP_BEGIN}`.\n@a.md\n");
        let (_, after) = merge_agents(&agents("new", "@a.md\n"), &before);
        assert!(after.starts_with(STARTUP_BEGIN) && after.ends_with(&before));
    }

    #[test]
    fn agents_fenced_example_is_kept_and_a_live_block_is_added() {
        let example = agents("example", "");
        for before in [
            format!("```md\n{example}```\n@a.md\n"),
            format!("~~~~\n```\n~~~\n{example}~~~~\n@a.md\n"),
            format!("~~~\n    ~~~\n{example}~~~\n@a.md\n"),
            format!("- ```sh\n  x\n  ```\n\n```\n{example}```\n@a.md\n"),
            format!("- a\n  10. ```sh\n      x\n      ```\n\n```\n{example}```\n@a.md\n"),
            format!("> ```sh\n> x\n> ```\n\n```\n{example}```\n@a.md\n"),
        ] {
            let source = agents("new", "@a.md\n");
            let (_, after) = merge_agents(&source, &before);
            assert_eq!(
                after,
                format!("{STARTUP_BEGIN}\nnew\n{STARTUP_END}\n\n{before}")
            );
            assert_eq!(merge_agents(&source, &after), (0, after.clone()));
        }
        // Inline code that looks like a fence does not hide a real block.
        for text in [
            "```x```",
            "- ```sh\n  x\n  ```",
            "- item\n1. ข้อ\n> quote\n---\n2026",
        ] {
            let before = format!("{text}\n{}", agents("old", "@a.md\n"));
            let (_, after) = merge_agents(&agents("new", "@a.md\n"), &before);
            assert_eq!(after, before.replace("old", "new"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn agents_symlink_target_is_never_written() {
        let dir = tempdir().unwrap();
        let (ext, vault) = (dir.path().join("ext"), dir.path().join("vault"));
        let shared = dir.path().join("shared.md");
        write(&ext.join("AGENTS.md"), &agents("new", "@a.md\n@b.md\n"));
        write(&shared, "# Shared\n@a.md\n");
        fs::create_dir_all(&vault).unwrap();
        std::os::unix::fs::symlink(&shared, vault.join("AGENTS.md")).unwrap();
        assert_eq!(merge_harness_file(&ext, &vault, "AGENTS.md").unwrap(), 0);
        assert_eq!(fs::read_to_string(&shared).unwrap(), "# Shared\n@a.md\n");
        assert!(vault.join("AGENTS.md").is_symlink());
        // A dangling link must not create its target.
        fs::remove_file(&shared).unwrap();
        assert_eq!(merge_harness_file(&ext, &vault, "AGENTS.md").unwrap(), 0);
        assert!(!shared.exists());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_vault_file_is_still_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let (ext, vault) = (dir.path().join("ext"), dir.path().join("vault"));
        let file = vault.join("AGENTS.md");
        write(&ext.join("AGENTS.md"), &agents("new", "@a.md\n"));
        write(&file, "# Mine\n@a.md\n");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        if fs::OpenOptions::new().write(true).open(&file).is_ok() {
            return; // root ignores the mode
        }
        assert!(merge_harness_file(&ext, &vault, "AGENTS.md").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "# Mine\n@a.md\n");
    }

    #[cfg(unix)]
    #[test]
    fn agents_write_replaces_the_file_whole_and_keeps_its_mode() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempdir().unwrap();
        let (ext, vault) = (dir.path().join("ext"), dir.path().join("vault"));
        let file = vault.join("AGENTS.md");
        write(&ext.join("AGENTS.md"), &agents("new", "@a.md\n"));
        write(&file, "# Mine\n@a.md\n");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let inode = fs::metadata(&file).unwrap().ino();
        merge_harness_file(&ext, &vault, "AGENTS.md").unwrap();
        let after = fs::metadata(&file).unwrap();
        // A new inode: the old file was never truncated in place.
        assert_ne!(after.ino(), inode);
        assert_eq!(after.mode() & 0o777, 0o640);
        assert_eq!(
            fs::read_dir(&vault).unwrap().count(),
            1,
            "no temp file left"
        );
    }

    #[test]
    fn agents_source_without_a_block_changes_nothing() {
        let before = agents("mine", "@a.md\n");
        assert_eq!(merge_agents("@a.md\n", &before), (0, before.clone()));
    }

    #[test]
    fn unreadable_vault_file_is_not_overwritten() {
        let dir = tempdir().unwrap();
        let (ext, vault) = (dir.path().join("ext"), dir.path().join("vault"));
        write(&ext.join("AGENTS.md"), &agents("new", "@a.md\n"));
        fs::create_dir_all(&vault).unwrap();
        fs::write(vault.join("AGENTS.md"), [0xff, 0xfe, b'\n']).unwrap();
        assert!(merge_harness_file(&ext, &vault, "AGENTS.md").is_err());
        assert_eq!(
            fs::read(vault.join("AGENTS.md")).unwrap(),
            [0xff, 0xfe, b'\n']
        );
    }

    #[test]
    fn claude_and_gemini_text_between_markers_is_not_touched() {
        for name in ["CLAUDE.md", "GEMINI.md"] {
            let dir = tempdir().unwrap();
            let (ext, vault) = (dir.path().join("ext"), dir.path().join("vault"));
            let before = agents("mine", "@a.md\n");
            write(&ext.join(name), &agents("new", "@a.md\n"));
            write(&vault.join(name), &before);
            assert_eq!(merge_harness_file(&ext, &vault, name).unwrap(), 0);
            assert_eq!(fs::read_to_string(vault.join(name)).unwrap(), before);
        }
    }
}
