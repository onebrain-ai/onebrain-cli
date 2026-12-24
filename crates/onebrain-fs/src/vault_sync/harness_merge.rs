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
//!   2. `AGENTS.md` only, after that: bring the OneBrain startup block up to date.
//!      The text between the two markers belongs to OneBrain; it is replaced, or
//!      added at the top when the vault has none. Codex does not expand `@`-lines,
//!      so without this block it never loads the vault's instructions or memory.
//!      Damaged markers, a symlink or a failed write leave the file as it was,
//!      with a warning; they never fail the update.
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
/// First line of every block OneBrain ships. A release that changes it needs a
/// CLI that knows both, or existing vaults keep their old block with a warning.
const STARTUP_HEADING: &str = "## Required startup — before the first response";

const BLOCK_UPDATED: &str =
    "✓ vault-sync: updated the OneBrain startup block in AGENTS.md (your own text is unchanged)";

/// The three harness files vault-sync merges.
pub const HARNESS_FILES: [&str; 3] = ["CLAUDE.md", "GEMINI.md", "AGENTS.md"];

/// Merge a single harness file. Returns count of new `@`-import lines added.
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

    let vault_text = match fs::read_to_string(&dest_path) {
        Ok(t) => t,
        // There, but not readable as UTF-8 text: never overwrite the user's file.
        Err(e) if e.kind() != ErrorKind::NotFound => {
            eprintln!(
                "⚠ vault-sync: {filename} was not updated: {e}\n\
                 💡 make it readable and save it as UTF-8 text, then run `onebrain plugin update` again"
            );
            return Ok(0);
        }
        Err(_) => {
            // Vault copy doesn't exist — write repo version verbatim.
            fs::write(&dest_path, &repo_text)?;
            return Ok(count_at_lines(&repo_text));
        }
    };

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
    fs::write(&dest_path, merged)?;
    Ok(new_imports.len() as u64)
}

/// Bring the startup block in the vault's `AGENTS.md` up to date. The block is an
/// extra: whatever stops it is a warning, never a failed update.
fn refresh_startup_block(extracted_dir: &Path, vault_root: &Path) {
    let path = vault_root.join("AGENTS.md");
    let Ok(repo) = fs::read_to_string(extracted_dir.join("AGENTS.md")) else {
        return;
    };
    // `merge_harness_file` has already reported a file that cannot be read.
    let Ok(vault) = fs::read_to_string(&path) else {
        return;
    };
    let problem = match sync_startup_block(&repo, &vault) {
        Ok(None) => return,
        // A linked file may be shared with other folders.
        Ok(Some(_)) if path.is_symlink() => {
            "the file is a symlink\n💡 replace the link with a regular file".to_string()
        }
        Ok(Some(updated)) => match overwrite(&path, &updated) {
            Ok(()) => {
                eprintln!("{BLOCK_UPDATED}");
                return;
            }
            Err(e) => {
                let kept = match overwrite(&path, &vault) {
                    Err(_) if fs::read_to_string(&path).ok().as_ref() != Some(&vault) => {
                        " (the file may be damaged)"
                    }
                    _ => "",
                };
                format!("{e}{kept}\n💡 check that the file is writable and the disk is not full")
            }
        },
        Err(DamagedMarkers) => format!(
            "its markers are damaged, repeated or around other text\n\
             💡 remove every `{STARTUP_BEGIN}` and `{STARTUP_END}` line and the OneBrain text \
             between them"
        ),
    };
    eprintln!(
        "⚠ vault-sync: AGENTS.md startup block not updated, so Codex may start without this \
         vault's memory: {problem}, then run `onebrain plugin update` again"
    );
}

/// Overwrite a file without emptying it first: the space it has stays its own, so
/// the old text can go back even when a full disk or a quota stops the new one.
fn overwrite(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new().write(true).open(path)?;
    file.write_all(text.as_bytes())?;
    file.set_len(text.len() as u64)
}

/// Merge all three harness files. Returns total imports added.
pub fn merge_harness_files(extracted_dir: &Path, vault_root: &Path) -> std::io::Result<u64> {
    let mut total: u64 = 0;
    for filename in HARNESS_FILES {
        total += merge_harness_file(extracted_dir, vault_root, filename)?;
    }
    refresh_startup_block(extracted_dir, vault_root);
    Ok(total)
}

/// The markers are there, but not around exactly one block of OneBrain's.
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
            // A byte-order mark and YAML frontmatter only count at the very top.
            let at = frontmatter_end(vault);
            let (top, body) = vault.split_at(at);
            let gap = if at == vault.len() && top.contains("---") && !top.ends_with('\n') {
                eol
            } else {
                ""
            };
            format!("{top}{gap}{block}{eol}{eol}{body}")
        }
    };
    Ok((updated != vault).then_some(updated))
}

/// Where the text starts after a byte-order mark and closed YAML frontmatter.
fn frontmatter_end(text: &str) -> usize {
    let bom = text.len() - text.trim_start_matches('\u{feff}').len();
    let mut offset = bom;
    for (i, line) in text[bom..].split_inclusive('\n').enumerate() {
        offset += line.len();
        match (i, line.trim_end()) {
            (0, "---") => {}
            (0, _) => return bom,
            (_, "---") => return offset,
            _ => {}
        }
    }
    bom
}

/// Byte range of the startup block, from the begin marker through the end marker.
///
/// The range is replaced, so it must be ours beyond doubt: one marker of each
/// kind, alone on its line without indentation, with OneBrain's own heading as
/// the first line inside, no other marker, code fence or import inside, and no code
/// fence anywhere above it. Anything else is `DamagedMarkers`.
fn startup_block_range(text: &str) -> Result<Option<Range<usize>>, DamagedMarkers> {
    let (mut begins, mut ends) = (Vec::new(), Vec::new());
    let mut offset = 0;
    for raw in text.split_inclusive(['\n', '\r']) {
        let line = raw.trim_start_matches('\u{feff}');
        let start = offset + (raw.len() - line.len());
        offset += raw.len();
        let line = line.trim_end();
        match line.trim_start() {
            STARTUP_BEGIN | STARTUP_END if line.starts_with(char::is_whitespace) => {
                return Err(DamagedMarkers)
            }
            STARTUP_BEGIN => begins.push(start),
            STARTUP_END => ends.push(start + STARTUP_END.len()),
            _ => {}
        }
    }
    let (begin, end) = match (begins.as_slice(), ends.as_slice()) {
        ([], []) => return Ok(None),
        ([begin], [end]) if begin < end => (*begin, *end),
        _ => return Err(DamagedMarkers),
    };
    let inside = text[begin + STARTUP_BEGIN.len()..end - STARTUP_END.len()].trim_start();
    let ours = inside.lines().next().map(str::trim_end) == Some(STARTUP_HEADING)
        // Signs that the two markers do not belong together.
        && !["onebrain:startup:", "```", "~~~"].iter().any(|s| inside.contains(s))
        // Step (e) may have put one of the vault's imports in there.
        && !inside.split(['\n', '\r']).any(|l| l.starts_with('@'))
        // Below a code fence it may be an example in someone's own notes.
        && !["```", "~~~"].iter().any(|s| text[..begin].contains(s));
    ours.then_some(Some(begin..end)).ok_or(DamagedMarkers)
}

fn count_at_lines(text: &str) -> u64 {
    text.split('\n').filter(|l| l.starts_with('@')).count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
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
        format!("{STARTUP_BEGIN}\n{STARTUP_HEADING}\n{contract}\n{STARTUP_END}\n{rest}")
    }

    /// Merge `source` into a vault holding `before`; return (added, file after).
    fn merge_agents(source: &str, before: &str) -> (u64, String) {
        let dir = tempdir().unwrap();
        let (ext, vault) = (dir.path().join("ext"), dir.path().join("vault"));
        write(&ext.join("AGENTS.md"), source);
        write(&vault.join("AGENTS.md"), before);
        let added = merge_harness_files(&ext, &vault).unwrap();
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
            format!(
                "{STARTUP_BEGIN}\n{STARTUP_HEADING}\nread memory first\n{STARTUP_END}\n\n{legacy}"
            )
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
        // A shorter block leaves nothing of the longer one behind.
        let longer = before.replace("old", "a much longer old block");
        assert_eq!(merge_agents(&source, &longer), (0, after));
    }

    #[test]
    fn agents_new_imports_are_still_added_with_the_block() {
        let source = agents("new", "@a.md\n@b.md\n");
        let (added, after) = merge_agents(&source, "# Mine\n@a.md\n");
        assert_eq!(added, 1);
        assert_eq!(
            after,
            format!(
                "{STARTUP_BEGIN}\n{STARTUP_HEADING}\nnew\n{STARTUP_END}\n\n# Mine\n@b.md\n@a.md\n"
            )
        );
    }

    #[test]
    fn agents_block_follows_the_vault_line_endings_and_bom() {
        let source = agents("new", "@a.md\n");
        let (_, after) = merge_agents(&source, "\u{feff}# Mine\r\n@a.md\r\n");
        assert_eq!(
            after,
            format!("\u{feff}{STARTUP_BEGIN}\r\n{STARTUP_HEADING}\r\nnew\r\n{STARTUP_END}\r\n\r\n# Mine\r\n@a.md\r\n")
        );
        assert_eq!(merge_agents(&source, &after), (0, after.clone()));
        // An outdated block in such a file is replaced too.
        let old = after.replace("\r\nnew\r\n", "\r\nold\r\n");
        assert_ne!(old, after);
        assert_eq!(merge_agents(&source, &old), (0, after));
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
                "{STARTUP_BEGIN}\n{STARTUP_HEADING}\none\n  {STARTUP_END}\nMy notes.\n  {STARTUP_BEGIN}\ntwo\n{STARTUP_END}\n@a.md\n"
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
    fn agents_block_goes_below_frontmatter() {
        let source = agents("new", "@a.md\n");
        let block = agents("new", "\n");
        for (top, body) in [
            ("---\ntags: [ops]\n---\n", "# Mine\n@a.md\n"),
            ("\u{feff}---\ntags: [ops]\n---\n", "# Mine\n@a.md\n"),
            ("", "---\nnever closed\n@a.md\n"),
            ("", "# Mine\n---\n@a.md\n"),
        ] {
            let (_, after) = merge_agents(&source, &format!("{top}{body}"));
            assert_eq!(after, format!("{top}{block}{body}"));
            assert_eq!(merge_agents(&source, &after), (0, after.clone()));
        }
    }

    #[test]
    fn agents_frontmatter_at_the_end_of_the_file_stays_first() {
        for top in ["---\ntags: [ops]\n---", "---\ntags: [ops]\n--- "] {
            let source = agents("new", "");
            let (_, after) = merge_agents(&source, top);
            assert_eq!(after, format!("{top}\n{}", agents("new", "\n")));
            assert_eq!(merge_agents(&source, &after), (0, after.clone()));
        }
    }

    #[test]
    fn agents_markers_around_user_text_are_left_alone() {
        let example = format!("{STARTUP_BEGIN}\nKeep this example.\n{STARTUP_END}\n");
        let source = agents("new", "@a.md\n");
        for before in [
            format!("{example}@a.md\n"),
            format!("```\n{example}```\n@a.md\n"),
            format!("- ```sh\n  x\n  ```\n\n```\n{example}```\n@a.md\n"),
            format!("{example}\n{}", agents("old", "@a.md\n")),
            format!("{STARTUP_BEGIN}\n{STARTUP_HEADING}.sh\nmine\n{STARTUP_END}\n@a.md\n"),
            // OneBrain's heading with the user's own text, as an example.
            format!("```md\n\n{}\n```\n@a.md\n", agents("Read our checklist first.", "")),
            format!("> ```md\n# Example\n{}```\n@a.md\n", agents("Read our checklist first.", "")),
            // An import between the markers.
            agents("old\n@a.md", ""),
            agents("old\r@mine.md", "@a.md\n"),
            // Each marker in its own code fence.
            format!("```\n{STARTUP_BEGIN}\n{STARTUP_HEADING}\n```\nnotes\n```\n{STARTUP_END}\n```\n@a.md\n"),
            // A first end marker with text after it.
            format!("{STARTUP_BEGIN}\n{STARTUP_HEADING}\n{STARTUP_END} x\nnotes\n{STARTUP_END}\n@a.md\n"),
            // Lone carriage returns end a line too.
            format!("{STARTUP_BEGIN}\n{STARTUP_HEADING}\n{STARTUP_END}\rnotes\r{STARTUP_BEGIN}\n{STARTUP_HEADING}\n{STARTUP_END}\n@a.md\n"),
        ] {
            assert_eq!(merge_agents(&source, &before), (0, before.clone()));
        }
    }

    /// A release and a vault that both have `name`; returns (ext, vault, file).
    fn pair(dir: &Path, name: &str, source: &str, before: &str) -> (PathBuf, PathBuf, PathBuf) {
        let (ext, vault) = (dir.join("ext"), dir.join("vault"));
        write(&ext.join(name), source);
        write(&vault.join(name), before);
        let file = vault.join(name);
        (ext, vault, file)
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_files_still_get_imports_but_not_the_block() {
        for name in HARNESS_FILES {
            let dir = tempdir().unwrap();
            let source = agents("new", "@a.md\n@b.md\n");
            let (ext, vault, file) = pair(dir.path(), name, &source, "# Shared\n@a.md\n");
            let shared = dir.path().join("shared.md");
            fs::rename(&file, &shared).unwrap();
            std::os::unix::fs::symlink(&shared, &file).unwrap();
            assert_eq!(merge_harness_files(&ext, &vault).unwrap(), 1);
            assert!(file.is_symlink());
            assert_eq!(
                fs::read_to_string(&shared).unwrap(),
                "# Shared\n@b.md\n@a.md\n"
            );
        }
    }

    #[test]
    fn a_block_that_cannot_be_written_does_not_fail_the_update() {
        let dir = tempdir().unwrap();
        let before = "# Mine\n@a.md\n";
        let (ext, vault, file) = pair(dir.path(), "AGENTS.md", &agents("new", "@a.md\n"), before);
        let writable = fs::metadata(&file).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&file, read_only).unwrap();
        if fs::OpenOptions::new().write(true).open(&file).is_ok() {
            return; // root ignores the mode
        }
        assert_eq!(merge_harness_files(&ext, &vault).unwrap(), 0);
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        fs::set_permissions(&file, writable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn files_are_updated_in_place_even_in_a_read_only_folder() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        for name in HARNESS_FILES {
            let dir = tempdir().unwrap();
            let source = agents("new", "@a.md\n@b.md\n");
            let (ext, vault, file) = pair(dir.path(), name, &source, "# Mine\n@a.md\n");
            fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
            fs::set_permissions(&vault, fs::Permissions::from_mode(0o555)).unwrap();
            let before = fs::metadata(&file).unwrap();
            assert_eq!(merge_harness_files(&ext, &vault).unwrap(), 1);
            let after = fs::metadata(&file).unwrap();
            fs::set_permissions(&vault, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!((after.ino(), after.mode()), (before.ino(), before.mode()));
            let text = fs::read_to_string(&file).unwrap();
            assert!(text.ends_with("# Mine\n@b.md\n@a.md\n"), "{text}");
            assert_eq!(text.starts_with(STARTUP_BEGIN), name == "AGENTS.md");
        }
    }

    #[test]
    fn a_current_file_is_not_written_again() {
        let dir = tempdir().unwrap();
        let source = agents("new", "@a.md\n");
        let (ext, vault, file) = pair(dir.path(), "AGENTS.md", &source, &source);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let handle = fs::OpenOptions::new().write(true).open(&file).unwrap();
        handle.set_modified(old).unwrap();
        drop(handle);
        assert_eq!(merge_harness_files(&ext, &vault).unwrap(), 0);
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), old);
    }

    #[test]
    fn agents_new_import_is_not_lost_in_an_old_block() {
        let before = agents("old\n@a.md", "");
        let (added, after) = merge_agents(&agents("new", "@a.md\n@b.md\n"), &before);
        assert_eq!((added, after), (1, agents("old\n@b.md\n@a.md", "")));
    }

    #[test]
    fn agents_source_without_a_block_only_adds_imports() {
        let before = agents("mine", "@a.md\n");
        let after = agents("mine", "@b.md\n@a.md\n");
        assert_eq!(merge_agents("@a.md\n@b.md\n", &before), (1, after));
    }

    #[test]
    fn a_file_that_is_not_utf8_is_skipped_and_kept() {
        for name in HARNESS_FILES {
            let dir = tempdir().unwrap();
            let (ext, vault, file) = pair(dir.path(), name, &agents("new", "@a.md\n"), "");
            fs::write(&file, [0xff, 0xfe, b'\n']).unwrap();
            assert_eq!(merge_harness_files(&ext, &vault).unwrap(), 0);
            assert_eq!(fs::read(&file).unwrap(), [0xff, 0xfe, b'\n']);
        }
    }

    #[test]
    fn claude_and_gemini_only_get_imports() {
        for name in ["CLAUDE.md", "GEMINI.md"] {
            for (before, after) in [
                (agents("mine", "@a.md\n"), agents("mine", "@b.md\n@a.md\n")),
                ("# Mine\n@a.md\n".into(), "# Mine\n@b.md\n@a.md\n".into()),
            ] {
                let dir = tempdir().unwrap();
                let source = agents("new", "@a.md\n@b.md\n");
                let (ext, vault, file) = pair(dir.path(), name, &source, &before);
                assert_eq!(merge_harness_files(&ext, &vault).unwrap(), 1);
                assert_eq!(fs::read_to_string(&file).unwrap(), after);
            }
        }
    }
}
