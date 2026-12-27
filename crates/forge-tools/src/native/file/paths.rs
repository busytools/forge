//! The pure path predicates the file tools and the connector's gates share:
//! the automount and network-browse shapes, Node's path spellings and the
//! UNC/device path family moved from the reference's `marked` module.

use std::path::Path;

use crate::native::paths::resolve_path;

/// `JD`: the component case fold the `/net` host check uses (invisible
/// formatting characters removed, then `toUpperCase().toLowerCase()`, which
/// is the reference's long-s and U+200C handling).
pub(crate) fn folded_path_component(component: &str) -> String {
    let stripped: String = component
        .chars()
        .filter(|character| {
            !matches!(
                character,
                '\u{200c}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{206a}'..='\u{206f}'
                    | '\u{feff}'
            )
        })
        .collect();
    stripped.to_uppercase().to_lowercase()
}

/// `Q_`/`ur`'s plain case fold: the bare-root and browse predicates use
/// `toLowerCase()` with no invisible-character strip (measured contrast with
/// the host check's `JD`).
pub(crate) fn plain_path_component(component: &str) -> String {
    component.to_lowercase()
}

/// The normalized path components the reference's `sr`/`ur` walk: empty and
/// `.` segments dropped, `..` popping the previous component.
pub(crate) fn normalized_path_components(path: &str) -> Vec<&str> {
    let mut components = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            other => components.push(other),
        }
    }
    components
}

/// `C`: an automount root's component prefix, `/net/<host>` or
/// `/Network/Servers/<host>` (the latter is the browse surface's own
/// automount, which the reference reports as the `/net` map).
pub(crate) fn automount_prefix(components: &[&str]) -> bool {
    (components.len() == 2 && folded_path_component(components[0]) == "net")
        || (components.len() == 3
            && folded_path_component(components[0]) == "network"
            && folded_path_component(components[1]) == "servers")
}

/// One spelling's automount arm: `Some(true)` for the hosts map, `Some(false)`
/// for the browse surface, `None` otherwise.
pub fn candidate_automount(path: &str) -> Option<bool> {
    if automount_hosts_path(path) || net_root_path(path) {
        Some(true)
    } else if network_browse_path(path) {
        Some(false)
    } else {
        None
    }
}

/// `zr`: the path's walk reaches an automount root at any prefix. `pve`
/// requires an absolute path first, so a relative `net/foo` never matches.
pub fn automount_hosts_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    let mut prefix = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => continue,
            ".." => {
                prefix.pop();
                continue;
            }
            other => prefix.push(other),
        }
        if automount_prefix(&prefix) {
            return true;
        }
    }
    false
}

/// `Q_`: the bare `/net` automount root. `Q_` requires an absolute path.
pub fn net_root_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    let components = normalized_path_components(path);
    components.len() == 1 && plain_path_component(components[0]) == "net"
}

/// `hA`: the `/Network` browse surface (any path whose first component is
/// Network, after the automount check above has run). `T2` requires an
/// absolute path.
pub fn network_browse_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    normalized_path_components(path)
        .first()
        .is_some_and(|component| plain_path_component(component) == "network")
}

/// `Hd`: the shapes the reference refuses to stat before a search. Its
/// existence check is skipped for a UNC form, an automount path or the
/// `/Network` browse surface, so a missing `/net` root answers "No files
/// found" rather than the directory error.
pub(crate) fn search_root_defense_skip(path: &str) -> bool {
    is_unc_path(path) || automount_hosts_path(path) || network_browse_path(path)
}

/// The spelling the automount sentence prints: Node's `path.normalize`
/// keeps one trailing slash (`/net/` stays `/net/`), so the displayed path
/// does too while `.` and `..` segments collapse.
pub fn node_normalized_display(path: &str) -> String {
    let components = normalized_path_components(path);
    let mut out = format!("/{}", components.join("/"));
    if path.ends_with('/') && !components.is_empty() {
        out.push('/');
    }
    out
}

/// `et`, the reference's `getPath` normalizer: an absolute input is
/// normalized (a trailing separator survives), a relative one is resolved
/// against the working directory.
pub(crate) fn node_et_spelling(raw: &str, cwd: &Path) -> String {
    if Path::new(raw).is_absolute() {
        node_normalized_display(raw)
    } else {
        resolve_path(raw, cwd).to_string_lossy().into_owned()
    }
}

/// `R2`: `Mount.test(value) || (value.includes("??") &&
/// Mount.test(path.win32.normalize(value)))`. Resolving `..` can expose a
/// leading `??` directory (`/foo/../??/bar`), while a `??` deeper in the path
/// stays a normal name.
pub(crate) fn is_device_path(value: &str) -> bool {
    device_prefix(value) || (value.contains("??") && device_prefix(&win32_normalize_device(value)))
}

/// `Mt`: `^[\\/]\?\?[\\/]`.
fn device_prefix(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('/' | '\\'))
        && chars.next() == Some('?')
        && chars.next() == Some('?')
        && matches!(chars.next(), Some('/' | '\\'))
}

/// `path.win32.normalize` restricted to the leading segments the device test
/// reads: `..` segments are resolved if the path is absolute.
fn win32_normalize_device(value: &str) -> String {
    let replaced = value.replace('\\', "/");
    let absolute = replaced.starts_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in replaced.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if !segments.is_empty() {
                    segments.pop();
                }
            }
            part => segments.push(part),
        }
    }
    if absolute { format!("/{}", segments.join("/")) } else { segments.join("/") }
}

/// `On`: a UNC form (two leading separators, either kind counts at each
/// position, so a mixed pair does too) or a device path (`R2`).
pub(crate) fn is_unc_path(value: &str) -> bool {
    let mut chars = value.chars();
    let double =
        matches!(chars.next(), Some('/' | '\\')) && matches!(chars.next(), Some('/' | '\\'));
    double || is_device_path(value)
}

/// `wl`: a WSL UNC path (`//wsl$/...`, `\\wsl$\...`, or the `.localhost`
/// form) with a host. The reference's regex takes either separator at each
/// position.
#[cfg(test)]
pub(super) fn is_wsl_unc(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let mut chars = lower.chars();
    if !(matches!(chars.next(), Some('/' | '\\')) && matches!(chars.next(), Some('/' | '\\'))) {
        return false;
    }
    let rest = &lower[2..];
    let rest = if let Some(rest) = rest.strip_prefix("wsl$") {
        rest
    } else if let Some(rest) = rest.strip_prefix("wsl.localhost") {
        rest
    } else {
        return false;
    };
    let Some(rest) = rest.strip_prefix(['/', '\\']) else {
        return false;
    };
    let host = rest.split(['/', '\\']).next().unwrap_or_default();
    !host.is_empty() && !host.chars().all(|character| matches!(character, '.' | ' '))
}
