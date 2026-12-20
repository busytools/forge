//! The document read: one file from a session's tree, bounded, as bytes
//! with a kind.
//!
//! Resolution is against the session's own working directory, and nothing
//! outside that tree reads unless it sits under one of the project's
//! configured document roots or the project's derived documents root - the
//! check is on the canonicalized path, so a `..` walk, an absolute path
//! and a symlink pointing out are all refused the same way, and a spell
//! the filesystem will not resolve is refused rather than read through its
//! lexical collapse. A root that is not absolute names no root and is
//! skipped. When the cwd itself cannot be canonicalized, a request that
//! does not depend on it still resolves: an absolute path under an admitted
//! root, or a relative path under the documents root when one is given; an
//! absolute path outside every root is refused as outside the tree, and
//! every other request reports the cwd unreadable. The read is bounded by a
//! ceiling and detects the kind by extension. Every refusal is a sentence
//! naming its reason, because the reason is what a viewer draws and what a
//! hand-off returns.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use forge_primitives::document::{DocumentKind, DocumentRead};

/// Why a document could not be read. Every arm is a sentence a viewer draws
/// and a hand-off returns, so the reason travels with the refusal.
#[derive(Debug, thiserror::Error)]
pub enum DocumentRefusal {
    #[error("the path resolves outside the session's tree: {path}")]
    OutsideTheTree { path: String },
    #[error("no document at {path}")]
    Missing { path: String },
    #[error("the document could not be read: {path} ({why})")]
    Unreadable { path: String, why: String },
    #[error("the document is {}, over the {} ceiling", mib(*size_bytes), mib(*ceiling_bytes))]
    OverCeiling { size_bytes: u64, ceiling_bytes: u64 },
    #[error("a PDF opens read-only; it cannot be handed reviewable")]
    PdfNotReviewable,
    #[error("the document is not UTF-8 text: {path}")]
    NotUtf8 { path: String },
}

/// Read one document out of `cwd`'s tree, or under one of `document_roots`.
///
/// `path` resolves against `cwd`; this is [`read_with_documents_root`] with
/// no documents root. When `cwd` cannot be canonicalized, an absolute path
/// under one of `document_roots` still resolves, an absolute path outside
/// every root refuses as outside the tree, and a relative path reports the
/// cwd unreadable.
///
/// The read answers whether the DOCUMENT is
/// reviewable - the commentable set the hand-off has always offered, by
/// extension, while a PDF and a binary open read-only - so a viewer's door
/// does not depend on how the page was reached. The Files reader's wider
/// UTF-8 drawing classification is the CLIENT's policy, not this read's:
/// the wire keeps the hand-off's extension kind, so the hand-off viewer and
/// its documented behaviour are unchanged. The request's
/// `reviewable` flag asks the hand-off's own question and is refused for a
/// PDF, whose kind can never carry a review. The read is bounded by
/// `ceiling_bytes`, and a refusal names its reason.
///
/// `document_roots` are the extra roots the project allows - the
/// `document_roots` entries of its `forge.toml` project. A root that is not
/// absolute names no root and is skipped. Each remaining root is
/// canonicalized before the comparison, like the requested path, so a
/// root behind a symlink is judged by where it really points; a root
/// that cannot be canonicalized is compared lexically, which refuses
/// nothing a resolvable path would have been allowed under.
pub fn read(
    cwd: &Path,
    document_roots: &[PathBuf],
    path: &str,
    reviewable: bool,
    ceiling_bytes: u64,
) -> Result<DocumentRead, DocumentRefusal> {
    read_with_documents_root(cwd, document_roots, None, path, reviewable, ceiling_bytes)
}

/// [`read`], with the project's derived documents directory as one more
/// admitted root and relative-path fallback: a relative `path` that misses
/// under `cwd` resolves under `documents_root`, while an absolute `path`
/// under it is admitted.
///
/// The cwd is always tried first, and an existing candidate that lies
/// outside the tree is refused as the escape it is rather than falling
/// through to the documents root. A relative path whose lexical
/// normalization escapes the documents root is refused the same way, and
/// a miss under both names the documents-root candidate. A `documents_root`
/// that is not absolute names no root and is treated as absent, like a
/// non-absolute configured root.
///
/// When the cwd cannot be canonicalized, an absolute path under an admitted
/// root still resolves on its own, and an absolute path outside every root
/// refuses as outside the tree; with `documents_root` set a relative path
/// resolves under it (an unreadable candidate keeps its own refusal; a miss
/// there reports the cwd unreadable); every other request reports the cwd
/// unreadable. `read` is this function with `documents_root` `None`, so it
/// keeps that absolute-under-configured-root fallback and has no documents
/// root to fall through to.
pub fn read_with_documents_root(
    cwd: &Path,
    document_roots: &[PathBuf],
    documents_root: Option<&Path>,
    path: &str,
    reviewable: bool,
    ceiling_bytes: u64,
) -> Result<DocumentRead, DocumentRefusal> {
    let resolved = resolve_with_documents_root(cwd, document_roots, documents_root, path)?;
    let metadata = std::fs::metadata(&resolved).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            DocumentRefusal::Missing { path: path.to_owned() }
        } else {
            DocumentRefusal::Unreadable { path: path.to_owned(), why: err.to_string() }
        }
    })?;
    if !metadata.is_file() {
        return Err(DocumentRefusal::Unreadable {
            path: path.to_owned(),
            why: "not a file".to_owned(),
        });
    }
    if metadata.len() > ceiling_bytes {
        return Err(DocumentRefusal::OverCeiling { size_bytes: metadata.len(), ceiling_bytes });
    }
    let kind = kind_of(&resolved);
    if matches!(kind, DocumentKind::Pdf) && reviewable {
        return Err(DocumentRefusal::PdfNotReviewable);
    }
    let file = File::open(&resolved).map_err(|err| DocumentRefusal::Unreadable {
        path: path.to_owned(),
        why: err.to_string(),
    })?;
    // Taken rather than read whole: the ceiling bounds the allocation even
    // for a file that grew past the metadata check.
    let mut bytes = Vec::new();
    let mut bounded = file.take(ceiling_bytes + 1);
    bounded.read_to_end(&mut bytes).map_err(|err| DocumentRefusal::Unreadable {
        path: path.to_owned(),
        why: err.to_string(),
    })?;
    if bytes.len() as u64 > ceiling_bytes {
        return Err(DocumentRefusal::OverCeiling { size_bytes: bytes.len() as u64, ceiling_bytes });
    }
    // A file the hand-off has always treated as text must still decode: a
    // corrupt markdown, code, HTML or SVG file is refused, not handed on.
    if reviewable_kind(&kind) && std::str::from_utf8(&bytes).is_err() {
        return Err(DocumentRefusal::NotUtf8 { path: path.to_owned() });
    }
    let can_review = reviewable_kind(&kind);
    let content_hash = crate::git_diff::resolver::content_hash_bytes(&bytes);
    Ok(DocumentRead { path: resolved, kind, bytes, reviewable: can_review, content_hash })
}

/// Resolve `path` inside `cwd`'s tree, a configured `document_roots`
/// entry, or `documents_root` - see [`read_with_documents_root`].
fn resolve_with_documents_root(
    cwd: &Path,
    document_roots: &[PathBuf],
    documents_root: Option<&Path>,
    path: &str,
) -> Result<PathBuf, DocumentRefusal> {
    let documents_root = admitted_documents_root(documents_root);
    let root = match cwd.canonicalize() {
        Ok(root) => root,
        Err(err) => {
            // Best effort: a request that does not depend on the cwd - an
            // absolute path under an admitted root, or a relative path under
            // the documents root - still resolves; only one that needs the
            // cwd's tree reports the cwd as unreadable.
            return resolve_without_cwd(cwd, &err, document_roots, documents_root, path);
        }
    };
    if !Path::new(path).is_absolute() {
        return resolve_relative_with_cwd(&root, document_roots, documents_root, path);
    }
    let (resolved, walked) = match resolve(&root, path) {
        Landed::Walked(resolved) => (resolved, true),
        Landed::Collapsed(resolved) => (resolved, false),
    };
    if !resolved.starts_with(&root) && !under_any_root(document_roots, documents_root, &resolved) {
        return Err(DocumentRefusal::OutsideTheTree { path: path.to_owned() });
    }
    if !walked {
        // The spell does not resolve and the collapse is a different
        // path, so nothing is opened through it: the spell names
        // nothing, which is the miss it reports.
        return Err(DocumentRefusal::Missing { path: path.to_owned() });
    }
    Ok(resolved)
}

/// Resolve a relative `path` against the canonical cwd `root`.
///
/// A canonical hit under the tree or an admitted root resolves; an
/// existing candidate outside every root is refused as the escape it is.
/// A dangling symlink at the cwd candidate is a cwd hit whose target is
/// missing, never a miss retried under the documents root; a canonicalize
/// error that is not `NotFound` is unreadable. Only a genuine miss inside
/// the tree falls through to the documents root: a missing path under a
/// configured root keeps the old refusal naming the path as given, and an
/// escaping parent stays an outside-tree refusal.
fn resolve_relative_with_cwd(
    root: &Path,
    document_roots: &[PathBuf],
    documents_root: Option<&Path>,
    path: &str,
) -> Result<PathBuf, DocumentRefusal> {
    let candidate = root.join(path);
    match candidate.canonicalize() {
        Ok(canonical) => {
            if canonical.starts_with(root)
                || under_any_root(document_roots, documents_root, &canonical)
            {
                return Ok(canonical);
            }
            Err(DocumentRefusal::OutsideTheTree { path: path.to_owned() })
        }
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(DocumentRefusal::Unreadable { path: path.to_owned(), why: err.to_string() })
        }
        Err(_) => {
            match std::fs::symlink_metadata(&candidate) {
                Ok(_) => return Err(DocumentRefusal::Missing { path: path.to_owned() }),
                Err(meta_err) if meta_err.kind() != std::io::ErrorKind::NotFound => {
                    return Err(DocumentRefusal::Unreadable {
                        path: path.to_owned(),
                        why: meta_err.to_string(),
                    });
                }
                Err(_) => {}
            }
            let (resolved, walked) = match resolve(root, path) {
                Landed::Walked(resolved) => (resolved, true),
                Landed::Collapsed(resolved) => (resolved, false),
            };
            if !resolved.starts_with(root) {
                if under_any_root(document_roots, None, &resolved) {
                    // Old classification for a missing path under a
                    // configured root: it names the path as given, never
                    // the documents-root candidate.
                    return if walked {
                        Ok(resolved)
                    } else {
                        Err(DocumentRefusal::Missing { path: path.to_owned() })
                    };
                }
                return Err(DocumentRefusal::OutsideTheTree { path: path.to_owned() });
            }
            if !walked {
                return Err(DocumentRefusal::Missing { path: path.to_owned() });
            }
            if let Some(documents) = documents_root {
                return resolve_under_documents_root(path, documents);
            }
            Ok(resolved)
        }
    }
}

/// Resolve `path` when `cwd` could not be canonicalized. An absolute path
/// under an admitted root resolves on its own and one outside every root
/// refuses as outside the tree; a relative path resolves under the documents
/// root when it is there, a miss there falling through to the cwd sentence
/// while an escape or an unreadable candidate keeps its own refusal; every
/// other request depends on the cwd and names it as unreadable.
fn resolve_without_cwd(
    cwd: &Path,
    err: &std::io::Error,
    document_roots: &[PathBuf],
    documents_root: Option<&Path>,
    path: &str,
) -> Result<PathBuf, DocumentRefusal> {
    let cwd_unreadable =
        || DocumentRefusal::Unreadable { path: cwd.display().to_string(), why: err.to_string() };
    if Path::new(path).is_absolute() {
        let (resolved, walked) = match resolve(Path::new(""), path) {
            Landed::Walked(resolved) => (resolved, true),
            Landed::Collapsed(resolved) => (resolved, false),
        };
        if !under_any_root(document_roots, documents_root, &resolved) {
            return Err(DocumentRefusal::OutsideTheTree { path: path.to_owned() });
        }
        if !walked {
            return Err(DocumentRefusal::Missing { path: path.to_owned() });
        }
        return Ok(resolved);
    }
    if let Some(documents) = documents_root {
        match resolve_under_documents_root(path, documents) {
            Ok(resolved) => return Ok(resolved),
            Err(DocumentRefusal::Missing { .. }) => {}
            Err(refusal) => return Err(refusal),
        }
    }
    Err(cwd_unreadable())
}

/// Resolve a relative `path` that missed under the cwd against
/// `documents_root`: reject a lexical escape, canonicalize an existing
/// candidate and require it inside the root, and name the candidate when
/// it is missing.
fn resolve_under_documents_root(
    path: &str,
    documents_root: &Path,
) -> Result<PathBuf, DocumentRefusal> {
    let canonical_root = canonical_or_lexical(documents_root);
    if !lexical(&canonical_root.join(path)).starts_with(&canonical_root) {
        return Err(DocumentRefusal::OutsideTheTree { path: path.to_owned() });
    }
    let candidate = canonical_root.join(path);
    match std::fs::symlink_metadata(&candidate) {
        Ok(_) => match candidate.canonicalize() {
            Ok(canonical) if canonical.starts_with(&canonical_root) => Ok(canonical),
            Ok(_) => Err(DocumentRefusal::OutsideTheTree { path: path.to_owned() }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Err(DocumentRefusal::Missing { path: candidate.display().to_string() })
            }
            Err(err) => {
                Err(DocumentRefusal::Unreadable { path: path.to_owned(), why: err.to_string() })
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(DocumentRefusal::Missing { path: candidate.display().to_string() })
        }
        Err(err) => {
            Err(DocumentRefusal::Unreadable { path: path.to_owned(), why: err.to_string() })
        }
    }
}

/// The extensions whose files the hand-off can carry a review on.
///
/// **This is the hand-off's set, not the drawing policy.** The Files reader
/// draws by the client's per-format policy - any UTF-8 file is text, an SVG
/// is a picture - while a hand-off keeps its commentable set exactly as it
/// was, so a `.rs` document still draws as it did and an extensionless
/// Justfile opens read-only. A language added here is one the hand-off
/// should comment, which is a different question from whether the reader can
/// draw it.
const TEXT_EXTENSIONS: &[&str] = &[
    "rs", "ts", "mts", "cts", "tsx", "js", "mjs", "cjs", "jsx", "svelte", "py", "go", "json",
    "toml", "yaml", "yml", "sh", "bash", "zsh", "css", "xml", "sql", "kt", "kts", "md", "markdown",
    "ini", "txt",
];

/// Whether a kind can carry a review at all: markdown, text, HTML, SVG
/// and the code kinds draw as comment targets (the hand-off's comments
/// ride a document read), and a PDF or an unrecognised kind opens
/// read-only.
fn reviewable_kind(kind: &DocumentKind) -> bool {
    match kind {
        DocumentKind::Markdown | DocumentKind::Text | DocumentKind::Html | DocumentKind::Svg => {
            true
        }
        DocumentKind::Other(ext) => TEXT_EXTENSIONS.contains(&ext.as_str()),
        DocumentKind::Pdf => false,
    }
}

/// A root as it resolves, or as it was written when it cannot be
/// canonicalized (a missing root).
fn canonical_or_lexical(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| lexical(root))
}

/// Whether `resolved` sits under one of the document roots or the derived
/// `documents_root`. The comparison is by path component - `Path::starts_with` -
/// so `MadnessX` is not under a `Madness` root.
///
/// A root that is not absolute names no location: it is skipped, as
/// [`admitted_documents_root`] does for the derived root, rather than
/// canonicalized against the process launch directory.
///
/// The root is compared both as it resolves and as it was written: a
/// MISSING path falls back to a lexical walk built from the request's
/// own spelling, so a root reached through a symlink would otherwise
/// refuse a missing document as an escape that its in-tree twin reports
/// missing. The spelled arm can only ever match a path that is not on
/// disk, which is what keeps it from admitting an escape.
fn under_any_root(
    document_roots: &[PathBuf],
    documents_root: Option<&Path>,
    resolved: &Path,
) -> bool {
    document_roots
        .iter()
        .map(PathBuf::as_path)
        .filter(|root| root.is_absolute())
        .chain(admitted_documents_root(documents_root))
        .any(|root| {
            let canonical = canonical_or_lexical(root);
            resolved.starts_with(&canonical) || resolved.starts_with(lexical(root))
        })
}

/// The derived documents root when it names a usable location: an empty
/// or relative value is treated as absent rather than compared, because
/// `Path::starts_with("")` admits every path.
fn admitted_documents_root(documents_root: Option<&Path>) -> Option<&Path> {
    documents_root.filter(|root| root.is_absolute())
}

/// What a requested path resolved to under `root`.
enum Landed {
    /// The path the read may open: canonical (every symlink in it
    /// resolved), or the spelled path itself when only its tail is
    /// missing - a `..` over a component that does not exist, say - so
    /// metadata on it can only report the miss.
    Walked(PathBuf),
    /// A spell the filesystem would not resolve, collapsed LEXICALLY
    /// into a DIFFERENT path. The rewrite can pop a `..` over a
    /// component that does not exist and expose a later symlink, so this
    /// path may exist, and may leave every root once its symlinks
    /// resolve. It is judged for the refusal's classification only, and
    /// never opened.
    Collapsed(PathBuf),
}

/// Where `path` lands under `root`. A missing file has no canonical
/// path, so its PARENT is canonicalized instead - what keeps the prefix
/// check honest for a path whose directory is a symlink out. A path that
/// canonicalizes neither way and needs no rewriting is `Walked` as the
/// spelled path itself; one the collapse rewrites is `Collapsed`, so a
/// `..` climbing past the root is still an escape when the chain it
/// climbs through is not on disk, and a spell that collapses onto a
/// symlink out is never read through the rewrite.
fn resolve(root: &Path, path: &str) -> Landed {
    let joined = root.join(path);
    if let Ok(full) = joined.canonicalize() {
        return Landed::Walked(full);
    }
    if let (Some(parent), Some(name)) = (joined.parent(), joined.file_name())
        && let Ok(parent) = parent.canonicalize()
    {
        return Landed::Walked(parent.join(name));
    }
    let collapsed = lexical(&joined);
    if collapsed == joined { Landed::Walked(joined) } else { Landed::Collapsed(collapsed) }
}

/// `path` with `.` dropped and `..` popped, filesystem untouched. Popping
/// past the root is a no-op, as it is for the OS.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The kind by extension, lowercased; an extension the list does not know
/// is kept as itself.
fn kind_of(path: &Path) -> DocumentKind {
    match path.extension().and_then(std::ffi::OsStr::to_str).map(str::to_lowercase) {
        None => DocumentKind::Other(String::new()),
        Some(ext) if ext == "md" => DocumentKind::Markdown,
        Some(ext) if ext == "pdf" => DocumentKind::Pdf,
        Some(ext) if ext == "txt" => DocumentKind::Text,
        Some(ext) if ext == "html" || ext == "htm" => DocumentKind::Html,
        Some(ext) if ext == "svg" => DocumentKind::Svg,
        Some(ext) => DocumentKind::Other(ext),
    }
}

/// A byte count as a refusal writes it: whole MiB bare, otherwise one
/// decimal. Tenths in integer space, so no float rounding enters a
/// sentence a reader acts on.
fn mib(bytes: u64) -> String {
    const MIB: u128 = 1024 * 1024;
    let tenths = (u128::from(bytes) * 10) / MIB;
    if tenths.is_multiple_of(10) {
        format!("{} MiB", tenths / 10)
    } else {
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use forge_primitives::document::DocumentKind;
    use tempfile::TempDir;

    use super::{DocumentRefusal, read, read_with_documents_root};

    /// 1 MiB, so the over-ceiling case is small rather than a 10 MiB fixture.
    const CEILING: u64 = 1024 * 1024;

    fn fixture() -> TempDir {
        tempfile::tempdir().expect("a tempdir")
    }

    /// Write `rel` under `root`, creating parents.
    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdirs");
        }
        std::fs::write(path, bytes).expect("write fixture");
    }

    /// The control: a document inside the tree reads, resolved to its
    /// canonical absolute path - and the cwd is handed in UNCANONICALIZED,
    /// which on this machine is the `/var` -> `/private/var` case: a prefix
    /// check that skipped canonicalization would refuse every file here.
    #[test]
    fn a_document_inside_the_tree_reads_resolved_and_with_its_kind() {
        let dir = fixture();
        let root = dir.path().canonicalize().expect("the fixture canonicalizes");
        write(&root, "docs/readme.md", b"# hi\n");

        let document =
            read(dir.path(), &[], "docs/readme.md", false, CEILING).expect("the read lands");

        assert_eq!(document.kind, DocumentKind::Markdown);
        assert_eq!(document.bytes, b"# hi\n");
        assert_eq!(document.path, root.join("docs/readme.md"), "the resolved absolute path");
        assert!(document.reviewable, "a markdown document is reviewable whoever opened it");
        assert_eq!(
            document.content_hash,
            crate::git_diff::resolver::content_hash_bytes(b"# hi\n"),
            "and the document's own hash, which a thread's anchor compares against",
        );
    }

    /// The kinds the list starts with, by extension, case-insensitive; an
    /// extension the list does not know is kept as itself, and no extension
    /// is kept as none. **The kind is the hand-off's**, not the Files
    /// reader's drawing: the reader classifies UTF-8 by the client policy.
    #[test]
    fn each_extension_maps_to_its_kind_and_other_is_kept_as_itself() {
        let dir = fixture();
        write(dir.path(), "notes.md", b"# hi\n");
        write(dir.path(), "paper.PDF", b"%PDF-1.4 fake");
        write(dir.path(), "notes.txt", b"x");
        write(dir.path(), "notes.html", b"<p>hi</p>");
        write(dir.path(), "page.HTM", b"<p>hi</p>");
        write(dir.path(), "chart.svg", b"<svg/>");
        write(dir.path(), "sketch.rs", b"x");
        write(dir.path(), "LICENSE", b"x");

        let kind = |rel: &str| read(dir.path(), &[], rel, false, CEILING).expect("reads").kind;
        assert_eq!(kind("notes.md"), DocumentKind::Markdown);
        assert_eq!(kind("paper.PDF"), DocumentKind::Pdf, "the extension's case does not matter");
        assert_eq!(kind("notes.txt"), DocumentKind::Text);
        assert_eq!(kind("notes.html"), DocumentKind::Html);
        assert_eq!(kind("page.HTM"), DocumentKind::Html, "case-insensitive like the rest");
        assert_eq!(kind("chart.svg"), DocumentKind::Svg);
        assert_eq!(kind("sketch.rs"), DocumentKind::Other("rs".to_owned()));
        assert_eq!(kind("LICENSE"), DocumentKind::Other(String::new()), "no extension, none kept");
    }

    /// **The read answers whether the DOCUMENT is reviewable, not what the
    /// caller asked.** A markdown, text or code document a viewer opened
    /// cold - the request flag false - is reviewable all the same, so the
    /// hand-off draws its comments however the reader reached it; an
    /// extensionless file, a PDF and a binary are not, whatever the caller
    /// asked for. The Files reader still OPENS the extensionless text file:
    /// its drawing policy does not consult this flag.
    #[test]
    fn the_read_answers_the_documents_own_reviewability_not_the_callers_flag() {
        let dir = fixture();
        write(dir.path(), "plan.md", b"# hi\n");
        write(dir.path(), "notes.txt", b"x");
        write(dir.path(), "paper.pdf", b"%PDF-1.4 fake");
        write(dir.path(), "sketch.rs", b"fn main() {}");
        write(dir.path(), "Justfile", b"check:\n");
        write(dir.path(), "notes.weird", b"plain words\n");
        write(dir.path(), "report.html", b"<p>hi</p>");
        write(dir.path(), "mark.svg", b"<svg/>");
        write(dir.path(), "blob.png", b"\x89PNG fake");

        // The hand-off's commentable set, by extension, as it always was.
        for probe in ["plan.md", "notes.txt", "sketch.rs", "report.html", "mark.svg"] {
            let cold = read(dir.path(), &[], probe, false, CEILING).expect("reads");
            assert!(cold.reviewable, "{probe}: reviewable however the reader got there");
        }
        // An extensionless or unknown extension is not in the hand-off's
        // commentable set - the Files reader draws it, a hand-off does not.
        for probe in ["Justfile", "notes.weird"] {
            let text = read(dir.path(), &[], probe, false, CEILING).expect("reads");
            assert!(!text.reviewable, "{probe}: not in the hand-off's commentable set");
        }
        for probe in ["paper.pdf", "blob.png"] {
            let read_only = read(dir.path(), &[], probe, false, CEILING).expect("reads");
            assert!(!read_only.reviewable, "{probe}: read-only whatever the caller asked");
        }
    }

    #[test]
    fn a_missing_document_is_refused_by_name() {
        let dir = fixture();

        let refusal =
            read(dir.path(), &[], "docs/gone.md", false, CEILING).expect_err("nothing to read");

        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
        assert!(
            refusal.to_string().contains("docs/gone.md"),
            "the refusal names the path: {refusal}"
        );
    }

    /// Over the ceiling is refused naming both sizes, and the bytes are
    /// never read: the bound holds before anything is allocated.
    #[test]
    fn a_document_over_the_ceiling_is_refused_naming_its_size() {
        let dir = fixture();
        write(dir.path(), "big.txt", &vec![b'x'; 2 * 1024 * 1024]);

        let refusal =
            read(dir.path(), &[], "big.txt", false, CEILING).expect_err("over the ceiling");

        assert!(matches!(refusal, DocumentRefusal::OverCeiling { .. }), "{refusal:?}");
        let why = refusal.to_string();
        assert!(why.contains("2 MiB"), "names the document's size: {why}");
        assert!(why.contains("1 MiB"), "and the ceiling it is over: {why}");
    }

    /// Nothing outside the session's tree reads, and every shape of escape
    /// is refused BY NAME: a `..` walk, an absolute path, and a symlink that
    /// points out from inside. The targets all EXIST, so `missing` cannot be
    /// what refuses them.
    #[test]
    fn a_path_outside_the_session_tree_is_refused_by_name() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("the fixture canonicalizes");
        let cwd = base.join("tree").join("inner");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "outside.md", b"secret");
        std::os::unix::fs::symlink(base.join("outside.md"), cwd.join("link.md"))
            .expect("the escaping symlink");
        let absolute = base.join("outside.md").to_str().expect("utf8").to_owned();

        for probe in ["../../outside.md".to_owned(), absolute, "link.md".to_owned()] {
            let refusal = read(&cwd, &[], &probe, false, CEILING).expect_err("escapes never read");
            assert!(
                matches!(refusal, DocumentRefusal::OutsideTheTree { .. }),
                "{probe}: {refusal:?}"
            );
            assert!(refusal.to_string().contains(&probe), "the refusal names {probe}: {refusal}");
        }
    }

    /// A `..` walk whose target does not exist is still an ESCAPE, not a
    /// missing document: with no parent chain to canonicalize, the climb is
    /// decided lexically, so the refusal names the boundary rather than a
    /// file that was never there. A missing document INSIDE the tree keeps
    /// reading missing, parents absent or not - the control.
    #[test]
    fn an_escape_through_a_missing_parent_chain_refuses_as_outside_the_tree() {
        let dir = fixture();
        let root = dir.path().canonicalize().expect("canonical");
        let cwd = root.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");

        let refusal = read(&cwd, &[], "../../etc/hosts", false, CEILING)
            .expect_err("climbing out never reads, existing or not");
        assert!(
            matches!(refusal, DocumentRefusal::OutsideTheTree { .. }),
            "the boundary is the refusal: {refusal:?}",
        );

        let refusal = read(&cwd, &[], "gone/deeper/missing.md", false, CEILING)
            .expect_err("a missing document inside the tree still reads missing");
        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
    }

    /// A file under a configured document root reads exactly as an in-tree
    /// one does, and the root is handed in UNCANONICALIZED - on this
    /// machine `dir.path()` is the `/var` -> `/private/var` case - so
    /// the check canonicalizes both sides. An in-tree read with roots
    /// configured is the control: roots widen, they never narrow.
    #[test]
    fn a_document_under_a_document_root_reads_as_an_in_tree_one() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "vault/notes.md", b"# vault\n");
        write(&base, "tree/inside.md", b"# inside\n");
        let roots = vec![dir.path().join("vault")];

        let vaulted = base.join("vault/notes.md").to_str().expect("utf8").to_owned();
        let document = read(&cwd, &roots, &vaulted, false, CEILING).expect("a vault file reads");
        assert_eq!(document.kind, DocumentKind::Markdown, "the kind, as in-tree");
        assert_eq!(document.bytes, b"# vault\n");
        assert_eq!(document.path, base.join("vault/notes.md"), "resolved to its canonical path");

        let inside = read(&cwd, &roots, "inside.md", false, CEILING).expect("the tree reads");
        assert_eq!(inside.path, cwd.join("inside.md"), "the tree is not narrowed by the roots");
    }

    /// Outside the tree AND outside every root is the refusal it always
    /// was, in the same sentence: a `..` walk, an absolute path and a
    /// symlink pointing out are all refused by name with roots in play.
    #[test]
    fn a_path_outside_the_tree_and_every_root_still_refuses_by_name() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        std::fs::create_dir_all(base.join("vault")).expect("a root that holds nothing for it");
        write(&base, "outside.md", b"secret");
        std::os::unix::fs::symlink(base.join("outside.md"), cwd.join("link.md"))
            .expect("the escaping symlink");
        let absolute = base.join("outside.md").to_str().expect("utf8").to_owned();
        let roots = vec![dir.path().join("vault")];

        for probe in ["../outside.md".to_owned(), absolute, "link.md".to_owned()] {
            let refusal =
                read(&cwd, &roots, &probe, false, CEILING).expect_err("escapes never read");
            assert!(
                matches!(refusal, DocumentRefusal::OutsideTheTree { .. }),
                "{probe}: {refusal:?}"
            );
            assert!(refusal.to_string().contains(&probe), "the refusal names {probe}: {refusal}");
        }
    }

    /// A symlink under a root that points out of every root refuses:
    /// the canonicalized target is what the check sees, not the link's
    /// place. The root's own real file is the control.
    #[test]
    fn a_symlink_out_of_a_root_refuses() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "vault/real.md", b"# real\n");
        write(&base, "elsewhere/secret.md", b"secret");
        std::os::unix::fs::symlink(base.join("elsewhere/secret.md"), base.join("vault/link.md"))
            .expect("the escaping symlink");
        let roots = vec![base.join("vault")];

        let link = base.join("vault/link.md").to_str().expect("utf8").to_owned();
        let refusal = read(&cwd, &roots, &link, false, CEILING).expect_err("out of every root");
        assert!(matches!(refusal, DocumentRefusal::OutsideTheTree { .. }), "{refusal:?}");

        let real = base.join("vault/real.md").to_str().expect("utf8").to_owned();
        read(&cwd, &roots, &real, false, CEILING).expect("the root's own file still reads");

        // A DANGLING link out of every root reports missing rather than
        // an escape: its target does not exist, and the in-tree twin of
        // the same shape reports missing too. configuration.md states
        // this classification, so this pins it.
        std::os::unix::fs::symlink(base.join("elsewhere/gone.md"), base.join("vault/dangling.md"))
            .expect("the dangling symlink");
        let dangling = base.join("vault/dangling.md").to_str().expect("utf8").to_owned();
        let refusal = read(&cwd, &roots, &dangling, false, CEILING).expect_err("nothing there");
        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
    }

    /// A missing document under a document root reports MISSING, exactly as
    /// it does in-tree. The root here is reached through a symlink and
    /// the request is spelled the same way, with no chain below it on
    /// disk - the case where a canonical root compared against a
    /// lexically-collapsed path would refuse as an escape instead.
    #[test]
    fn a_missing_document_under_a_symlinked_document_root_reports_missing() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        std::fs::create_dir_all(base.join("vault")).expect("the vault");
        std::os::unix::fs::symlink(base.join("vault"), base.join("spelled")).expect("the symlink");
        let roots = vec![base.join("spelled")];

        let gone = base.join("spelled/gone/plan.md").to_str().expect("utf8").to_owned();
        let refusal = read(&cwd, &roots, &gone, false, CEILING).expect_err("nothing to read");
        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
        assert!(refusal.to_string().contains("gone/plan.md"), "names the path: {refusal}");
    }

    /// A sibling whose name starts with a root's is NOT inside it: the
    /// comparison is by path component, so `MadnessX` is not under a
    /// `Madness` root however their strings start.
    #[test]
    fn a_sibling_of_a_root_is_not_inside_it() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "Madness/plan.md", b"# plan\n");
        write(&base, "MadnessX/plan.md", b"# plan\n");
        let roots = vec![base.join("Madness")];

        let root_file = base.join("Madness/plan.md").to_str().expect("utf8").to_owned();
        read(&cwd, &roots, &root_file, false, CEILING).expect("the root itself reads");

        let sibling = base.join("MadnessX/plan.md").to_str().expect("utf8").to_owned();
        let refusal =
            read(&cwd, &roots, &sibling, false, CEILING).expect_err("a sibling is not inside");
        assert!(matches!(refusal, DocumentRefusal::OutsideTheTree { .. }), "{refusal:?}");
    }

    /// A spell whose `..` pops over a component that does not exist must
    /// never be READ through its lexical collapse: `nope/../link/passwd`
    /// collapses to `link/passwd`, and `link` is a symlink out of the
    /// tree, so opening the collapsed path would read the link's target.
    /// The spell names nothing, so it reports missing and nothing is
    /// opened through it. A plain missing file under the tree still
    /// reports missing, and the link asked for directly still refuses
    /// as the escape it is - the controls.
    #[test]
    fn a_spell_that_collapses_onto_an_escaping_symlink_reads_nothing() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        let outside = base.join("elsewhere");
        std::fs::create_dir_all(&outside).expect("the outside dir");
        write(&base, "elsewhere/passwd", b"secret");
        std::os::unix::fs::symlink(&outside, cwd.join("link")).expect("the escaping symlink");

        let refusal = read(&cwd, &[], "nope/../link/passwd", false, CEILING)
            .expect_err("a spell that names nothing never reads");
        assert!(
            matches!(refusal, DocumentRefusal::Missing { .. }),
            "the spell names nothing: {refusal:?}"
        );

        let refusal = read(&cwd, &[], "gone/deeper/missing.md", false, CEILING)
            .expect_err("a plain miss under the tree still reads missing");
        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");

        let refusal = read(&cwd, &[], "link/passwd", false, CEILING)
            .expect_err("the link asked for directly is the escape");
        assert!(matches!(refusal, DocumentRefusal::OutsideTheTree { .. }), "{refusal:?}");
    }

    /// A file the process cannot read is a refusal with the reason, not a
    /// partial document.
    #[test]
    fn an_unreadable_document_is_refused_with_the_reason() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = fixture();
        write(dir.path(), "locked.txt", b"x");
        let locked = dir.path().join("locked.txt");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("lock");

        let refusal = read(dir.path(), &[], "locked.txt", false, CEILING).expect_err("locked");

        // Unlocked before the assert so a failing explain leaves a deletable
        // fixture behind rather than one a cleanup walks around.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).expect("unlock");
        assert!(matches!(refusal, DocumentRefusal::Unreadable { .. }), "{refusal:?}");
        assert!(
            refusal.to_string().contains("locked.txt"),
            "the refusal names the path: {refusal}"
        );
    }

    /// A PDF reads read-only - and is refused the moment the hand-off asks
    /// for it reviewable, naming the reason. The rule lives in the READ, so
    /// every door onto a document refuses with the same sentence.
    #[test]
    fn a_pdf_reads_read_only_and_a_reviewable_flag_is_refused() {
        let dir = fixture();
        write(dir.path(), "paper.pdf", b"%PDF-1.4 fake");

        let document = read(dir.path(), &[], "paper.pdf", false, CEILING).expect("a PDF reads");
        assert_eq!(document.kind, DocumentKind::Pdf);
        assert_eq!(document.bytes, b"%PDF-1.4 fake");

        let refusal =
            read(dir.path(), &[], "paper.pdf", true, CEILING).expect_err("reviewable is refused");
        assert!(matches!(refusal, DocumentRefusal::PdfNotReviewable), "{refusal:?}");
        assert!(refusal.to_string().contains("read-only"), "names the reason: {refusal}");
    }

    #[test]
    fn a_zero_byte_document_reads_with_no_bytes() {
        let dir = fixture();
        write(dir.path(), "empty.md", b"");

        let document =
            read(dir.path(), &[], "empty.md", false, CEILING).expect("an empty file is a document");

        assert_eq!(document.kind, DocumentKind::Markdown);
        assert!(document.bytes.is_empty());
    }

    /// **A commentable extension that does not decode is still REFUSED**,
    /// as it always was: the hand-off cannot carry comments on bytes it
    /// cannot read, and a corrupt markdown file must not silently become a
    /// binary. A kind outside that set - an image, an unknown extension -
    /// is a binary read, which the Files reader draws as its notice.
    #[test]
    fn a_non_utf8_document_is_refused_when_commentable_and_binary_otherwise() {
        let dir = fixture();
        let bytes = [0xff, 0xfe, 0x00, 0x01];
        write(dir.path(), "broken.md", &bytes);
        write(dir.path(), "broken.txt", &bytes);
        write(dir.path(), "broken.rs", &bytes);
        write(dir.path(), "blob.png", &bytes);
        write(dir.path(), "noext", &bytes);

        for probe in ["broken.md", "broken.txt", "broken.rs"] {
            let refusal = read(dir.path(), &[], probe, false, CEILING)
                .expect_err("a commentable extension must decode");
            assert!(matches!(refusal, DocumentRefusal::NotUtf8 { .. }), "{probe}: {refusal:?}");
            assert!(refusal.to_string().contains("UTF-8"), "{probe}: names the reason: {refusal}");
        }

        for (probe, ext) in [("blob.png", "png"), ("noext", "")] {
            let binary =
                read(dir.path(), &[], probe, false, CEILING).expect("a binary read is a read");
            assert!(!binary.reviewable, "{probe}: binary is not reviewable");
            assert_eq!(binary.kind, DocumentKind::Other(ext.to_owned()), "{probe}: its extension");
        }
    }

    /// HTML and SVG are reviewable document kinds, so the same UTF-8 rule
    /// the hand-off has always applied to commentable files covers them too.
    #[test]
    fn non_utf8_html_is_refused() {
        let dir = fixture();
        let bytes = [0xff, 0xfe, 0x00, 0x01];
        write(dir.path(), "broken.html", &bytes);
        write(dir.path(), "broken.svg", &bytes);

        for probe in ["broken.html", "broken.svg"] {
            let refusal = read(dir.path(), &[], probe, false, CEILING)
                .expect_err("a reviewable document must decode");
            assert!(matches!(refusal, DocumentRefusal::NotUtf8 { .. }), "{probe}: {refusal:?}");
            assert!(refusal.to_string().contains("UTF-8"), "{probe}: names the reason: {refusal}");
        }
    }

    /// A relative path the cwd does not hold resolves under the given
    /// documents root, through the same canonical-or-lexical root rule as
    /// a configured root.
    #[test]
    fn a_relative_path_resolves_under_the_documents_root_after_cwd_misses() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = dir.path().join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "documents/specs/x.html", b"<p>x</p>");

        let document = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "specs/x.html",
            false,
            CEILING,
        )
        .expect("the documents root resolves it");

        assert_eq!(document.kind, DocumentKind::Html);
        assert_eq!(document.path, base.join("documents/specs/x.html"));
        assert!(document.reviewable);
    }

    /// The cwd is consulted first: when both hold the relative path, the
    /// in-tree file wins.
    #[test]
    fn a_cwd_candidate_wins_over_the_documents_root() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = base.join("documents");
        write(&base, "tree/specs/x.html", b"cwd");
        write(&base, "documents/specs/x.html", b"documents");

        let document = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "specs/x.html",
            false,
            CEILING,
        )
        .expect("the cwd candidate resolves");

        assert_eq!(document.bytes, b"cwd");
        assert_eq!(document.path, base.join("tree/specs/x.html"));
    }

    /// An absolute path under the documents root is admitted just as one
    /// under a configured document root is.
    #[test]
    fn an_absolute_path_under_the_documents_root_is_admitted() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = dir.path().join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "documents/specs/x.html", b"<p>x</p>");
        let absolute = documents.join("specs/x.html");
        let given = absolute.to_str().expect("utf8").to_owned();

        let document =
            read_with_documents_root(&cwd, &[], Some(documents.as_path()), &given, false, CEILING)
                .expect("an absolute path under the documents root is admitted");

        assert_eq!(document.path, base.join("documents/specs/x.html"));
    }

    /// A relative path whose lexical normalization escapes the documents
    /// root is refused with the existing sentence, naming the path as
    /// given - even when a file exists at the escaped location.
    #[test]
    fn a_relative_path_escaping_the_documents_root_refuses_by_name() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree").join("inner");
        let documents = base.join("nested").join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        std::fs::create_dir_all(&documents).expect("the documents root");
        write(&base, "nested/escape.html", b"<p>secret</p>");

        let refusal = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "../escape.html",
            false,
            CEILING,
        )
        .expect_err("an escaping relative path never reads");

        assert!(matches!(refusal, DocumentRefusal::OutsideTheTree { .. }), "{refusal:?}");
        assert!(
            refusal.to_string().contains("../escape.html"),
            "the refusal names the path as given: {refusal}"
        );
    }

    /// A dangling symlink at the cwd candidate is a cwd hit whose target is
    /// missing: it reports missing naming the path as given and never falls
    /// through to a documents-root file of the same name.
    #[test]
    fn a_dangling_symlink_at_the_cwd_candidate_is_a_cwd_hit_miss() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = base.join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "documents/link.md", b"# from the documents root\n");
        std::os::unix::fs::symlink(base.join("gone.md"), cwd.join("link.md"))
            .expect("the dangling symlink");

        let refusal = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "link.md",
            false,
            CEILING,
        )
        .expect_err("the dangling cwd link is a miss, not the documents file");

        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
        assert_eq!(
            refusal.to_string(),
            "no document at link.md",
            "the miss names the path as given",
        );
    }

    /// An escaping parent stays an outside-tree refusal naming the path as
    /// given: an existing target through a symlinked parent and a missing
    /// tail through the same parent never fall through to the documents
    /// root.
    #[test]
    fn an_escaping_symlinked_parent_refuses_as_outside_the_tree() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let outside = base.join("elsewhere");
        let documents = base.join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        std::fs::create_dir_all(&outside).expect("the outside dir");
        write(&base, "elsewhere/secret.md", b"secret");
        write(&base, "documents/link/secret.md", b"# documents copy\n");
        write(&base, "documents/link/gone.md", b"# documents copy\n");
        std::os::unix::fs::symlink(&outside, cwd.join("link")).expect("the escaping parent");
        let roots = vec![base.join("vault")];

        for probe in ["link/secret.md", "link/gone.md"] {
            let refusal = read_with_documents_root(
                &cwd,
                &roots,
                Some(documents.as_path()),
                probe,
                false,
                CEILING,
            )
            .expect_err("an escaping parent never reads or falls through");

            assert!(
                matches!(refusal, DocumentRefusal::OutsideTheTree { .. }),
                "{probe}: {refusal:?}",
            );
            assert!(
                refusal.to_string().contains(&format!(": {probe}")),
                "{probe}: names the path as given: {refusal}",
            );
        }
    }

    /// A relative path that misses under the cwd but lands under a
    /// configured document root keeps the old Missing naming the path as
    /// given, rather than falling through to the documents root.
    #[test]
    fn a_missing_relative_path_under_a_configured_root_keeps_the_path_as_given() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let vault = base.join("vault");
        let documents = base.join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        std::fs::create_dir_all(&vault).expect("the configured root");
        std::fs::create_dir_all(&documents).expect("the documents root");
        let roots = vec![vault];

        let refusal = read_with_documents_root(
            &cwd,
            &roots,
            Some(documents.as_path()),
            "../vault/gone.md",
            false,
            CEILING,
        )
        .expect_err("nothing to read under the configured root");

        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
        assert_eq!(
            refusal.to_string(),
            "no document at ../vault/gone.md",
            "the miss names the path as given",
        );
    }

    /// A canonicalize error that is not `NotFound` is unreadable, never a
    /// cwd miss that falls through to the documents root.
    #[test]
    fn a_non_missing_cwd_candidate_error_is_unreadable() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = base.join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "tree/blocker.md", b"a file");
        write(&base, "documents/blocker.md/child.md", b"# documents copy\n");

        let refusal = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "blocker.md/child.md",
            false,
            CEILING,
        )
        .expect_err("a file in the parent position is unreadable");

        assert!(
            matches!(&refusal, DocumentRefusal::Unreadable { path, .. } if path == "blocker.md/child.md"),
            "{refusal:?}",
        );
    }

    /// A documents-root candidate whose metadata or canonicalization fails
    /// for a reason other than `NotFound` is unreadable, not missing.
    #[test]
    fn a_non_missing_documents_root_candidate_error_is_unreadable() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = base.join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "documents/blocks.md", b"a file");

        let refusal = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "blocks.md/child.md",
            false,
            CEILING,
        )
        .expect_err("a file in the parent position is unreadable");

        assert!(
            matches!(&refusal, DocumentRefusal::Unreadable { path, .. } if path == "blocks.md/child.md"),
            "{refusal:?}",
        );
    }

    /// An unreadable documents root reports unreadable naming the path,
    /// rather than conflating the permission failure with a miss.
    #[test]
    fn an_unreadable_documents_root_reports_unreadable() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = base.join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        std::fs::create_dir_all(&documents).expect("the documents root");
        std::fs::set_permissions(&documents, std::fs::Permissions::from_mode(0o000))
            .expect("lock the documents root");

        let refusal = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "x.html",
            false,
            CEILING,
        )
        .expect_err("an unreadable root is not a miss");

        std::fs::set_permissions(&documents, std::fs::Permissions::from_mode(0o755))
            .expect("unlock the documents root");
        assert!(
            matches!(&refusal, DocumentRefusal::Unreadable { path, .. } if path == "x.html"),
            "{refusal:?}",
        );
    }

    /// When the path is missing under both the cwd and the documents root,
    /// the miss names the documents-root candidate it looked for.
    #[test]
    fn a_missing_document_names_the_documents_root_candidate() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = dir.path().join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        std::fs::create_dir_all(&documents).expect("the documents root");

        let refusal = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "specs/gone.html",
            false,
            CEILING,
        )
        .expect_err("nothing to read");

        assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
        let candidate = base.join("documents/specs/gone.html");
        assert_eq!(refusal.to_string(), format!("no document at {}", candidate.display()));
    }

    /// The control: with no documents root, the read is exactly what it
    /// was before - a file that exists only under the root is not found,
    /// and the refusal names the path as given.
    #[test]
    fn without_a_documents_root_the_read_keeps_todays_refusal() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "documents/specs/x.html", b"<p>x</p>");

        for refusal in [
            read_with_documents_root(&cwd, &[], None, "specs/x.html", false, CEILING)
                .expect_err("None never consults the documents root"),
            read(&cwd, &[], "specs/x.html", false, CEILING)
                .expect_err("the old read keeps its refusal"),
        ] {
            assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{refusal:?}");
            assert_eq!(refusal.to_string(), "no document at specs/x.html");
        }
    }

    /// A missing cwd does not refuse a request that does not depend on it:
    /// an absolute path under the documents root or a configured root, and
    /// a relative path under the documents root, still resolve. A relative
    /// path with no admitted root names the unreadable cwd.
    #[test]
    fn a_missing_cwd_still_resolves_paths_under_the_admitted_roots() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let missing_cwd = base.join("no-such-tree");
        let documents = base.join("documents");
        write(&base, "documents/specs/x.html", b"<p>x</p>");
        write(&base, "vault/notes.md", b"# vault\n");

        let absolute = documents.join("specs/x.html");
        let document = read_with_documents_root(
            &missing_cwd,
            &[],
            Some(documents.as_path()),
            absolute.to_str().expect("utf8"),
            false,
            CEILING,
        )
        .expect("an absolute path under the documents root resolves without a cwd");
        assert_eq!(document.path, base.join("documents/specs/x.html"));

        let document = read_with_documents_root(
            &missing_cwd,
            &[],
            Some(documents.as_path()),
            "specs/x.html",
            false,
            CEILING,
        )
        .expect("a relative path under the documents root resolves without a cwd");
        assert_eq!(document.path, base.join("documents/specs/x.html"));

        let roots = vec![base.join("vault")];
        let absolute_root = base.join("vault/notes.md");
        let document = read_with_documents_root(
            &missing_cwd,
            &roots,
            None,
            absolute_root.to_str().expect("utf8"),
            false,
            CEILING,
        )
        .expect("an absolute path under a configured root resolves without a cwd");
        assert_eq!(document.path, base.join("vault/notes.md"));

        let refusal =
            read_with_documents_root(&missing_cwd, &roots, None, "in-tree.md", false, CEILING)
                .expect_err("a relative path depends on the cwd");
        assert!(
            matches!(&refusal, DocumentRefusal::Unreadable { path, .. } if path == &missing_cwd.display().to_string()),
            "{refusal:?}",
        );

        // An absolute path outside every admitted root refuses as outside
        // the tree even with a missing cwd, the same classification the
        // readable-cwd arm gives it, rather than blaming the cwd.
        let outside = base.join("elsewhere.md");
        let outside = outside.to_str().expect("utf8");
        let refusal = read_with_documents_root(&missing_cwd, &roots, None, outside, false, CEILING)
            .expect_err("an absolute path outside every root is outside the tree");
        assert!(
            matches!(&refusal, DocumentRefusal::OutsideTheTree { path } if path == outside),
            "{refusal:?}",
        );
        assert!(
            refusal.to_string().contains(outside),
            "the refusal names the path: {refusal}",
        );
    }

    /// A missing cwd does not hide an unreadable documents-root candidate:
    /// when the derived root refuses the lookup, that refusal names the
    /// document path and cause rather than reporting the cwd unreadable.
    #[test]
    fn a_missing_cwd_with_an_unreadable_documents_root_candidate_reports_the_document_path() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let missing_cwd = base.join("no-such-tree");
        let documents = base.join("documents");
        std::fs::create_dir_all(&documents).expect("the documents root");
        std::fs::set_permissions(&documents, std::fs::Permissions::from_mode(0o000))
            .expect("lock the documents root");

        let refusal = read_with_documents_root(
            &missing_cwd,
            &[],
            Some(documents.as_path()),
            "x.html",
            false,
            CEILING,
        )
        .expect_err("an unreadable documents root is not a cwd miss");

        std::fs::set_permissions(&documents, std::fs::Permissions::from_mode(0o755))
            .expect("unlock the documents root");
        let DocumentRefusal::Unreadable { path, why } = &refusal else {
            panic!("expected an unreadable refusal naming the document: {refusal:?}");
        };
        assert_eq!(path, "x.html", "the refusal names the document path, not the cwd");
        assert!(!why.is_empty(), "the refusal carries the filesystem cause");
        let rendered = refusal.to_string();
        assert!(
            rendered.contains("x.html") && rendered.contains(why),
            "the sentence names the document path and cause: {rendered}",
        );
    }

    /// An empty or relative documents root names no root: it is treated as
    /// absent, so it neither admits an absolute path outside the tree nor
    /// catches a relative miss.
    #[test]
    fn an_empty_or_relative_documents_root_is_treated_as_absent() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "outside.md", b"secret");
        write(&base, "documents/specs/x.html", b"<p>x</p>");
        let absolute = base.join("outside.md").to_str().expect("utf8").to_owned();

        for root in [Some(Path::new("")), Some(Path::new("documents")), None] {
            let refusal = read_with_documents_root(&cwd, &[], root, &absolute, false, CEILING)
                .expect_err("no documents root admits an outside absolute path");
            assert!(
                matches!(refusal, DocumentRefusal::OutsideTheTree { .. }),
                "{root:?}: {refusal:?}",
            );

            let refusal = read_with_documents_root(&cwd, &[], root, "specs/x.html", false, CEILING)
                .expect_err("no documents root catches the relative miss");
            assert!(matches!(refusal, DocumentRefusal::Missing { .. }), "{root:?}: {refusal:?}");
            assert_eq!(
                refusal.to_string(),
                "no document at specs/x.html",
                "{root:?}: the miss names the path as given",
            );
        }
    }

    /// A relative path that leaves the cwd through a symlink into the
    /// derived documents root reads as an in-root document: the canonical
    /// candidate is judged against the derived root as well as the cwd.
    #[test]
    fn a_symlinked_cwd_path_into_the_documents_root_is_admitted() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        let documents = base.join("documents");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "documents/specs/x.html", b"<p>x</p>");
        std::os::unix::fs::symlink(&documents, cwd.join("derived")).expect("the symlink");

        let document = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "derived/specs/x.html",
            false,
            CEILING,
        )
        .expect("the symlinked path into the derived root resolves");

        assert_eq!(document.path, base.join("documents/specs/x.html"));
        assert_eq!(document.bytes, b"<p>x</p>");
    }

    /// A documents root reached through a symlink resolves through its
    /// canonical target and returns the canonical path.
    #[test]
    fn a_symlinked_documents_root_resolves() {
        let dir = fixture();
        let base = dir.path().canonicalize().expect("canonical");
        let cwd = base.join("tree");
        std::fs::create_dir_all(&cwd).expect("the session tree");
        write(&base, "vault/specs/x.html", b"<p>vaulted</p>");
        std::os::unix::fs::symlink(base.join("vault"), base.join("spelled")).expect("symlink");
        let documents = base.join("spelled");

        let document = read_with_documents_root(
            &cwd,
            &[],
            Some(documents.as_path()),
            "specs/x.html",
            false,
            CEILING,
        )
        .expect("a symlinked documents root resolves");

        assert_eq!(document.path, base.join("vault/specs/x.html"));
        assert_eq!(document.bytes, b"<p>vaulted</p>");
    }

    /// A relative configured root names no root: the check skips it rather
    /// than canonicalizing it against the process launch directory, so an
    /// absolute path under the process's cwd never becomes admitted by a
    /// relative spelling. The absolute root of the same directory still
    /// admits it.
    #[test]
    fn under_any_root_skips_a_relative_configured_root() {
        let cwd = std::env::current_dir().expect("the process cwd");
        let inside = cwd.join("documents").join("x.html");
        assert!(
            !super::under_any_root(&[std::path::PathBuf::from(".")], None, &inside),
            "a relative root must not admit a path through the process cwd",
        );
        assert!(
            super::under_any_root(std::slice::from_ref(&cwd), None, &inside),
            "the control: the absolute root admits the same path",
        );
    }
}
