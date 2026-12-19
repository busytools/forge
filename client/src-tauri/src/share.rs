//! The share sheet intake: files another app shared with forge.
//!
//! **Android's share sheet is the only intake in this cut.** The Kotlin half
//! (`SharePlugin`) copies each shared content URI into the app's cache, where
//! the grant cannot expire under a later upload, and answers the page with
//! absolute paths. The upload itself lives in the page, over its own socket;
//! the shell keeps the cache-root check and the block read (up to 1 MiB,
//! sliced into 64 KiB frames) the page streams from.

#[cfg(target_os = "android")]
use std::sync::Arc;

#[cfg(target_os = "android")]
use tauri::Manager as _;

/// One frame's payload cap, the chunk size the page's upload driver sends:
/// 64 KiB keeps the per-frame overhead small without a large allocation per
/// message.
#[cfg(any(target_os = "android", test))]
pub(crate) const CHUNK: usize = 64 * 1024;

/// The largest block one share read serves: 1 MiB keeps an upload's IPC round
/// trips and base64 copies to one per sixteen `CHUNK` frames.
#[cfg(any(target_os = "android", test))]
pub(crate) const READ_BLOCK: usize = 16 * CHUNK;

/// One file the share handed the app: the cache path, its display name, the
/// bytes the copy holds, and the provider's type when it published one.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SharedFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub mime: Option<String>,
}

/// What the Kotlin half answers: the copied files, why there are none, or -
/// when a share carried no stream at all - that it was a share of nothing.
///
/// **`empty` is its own fact, not an error**: a SEND with no stream draws the
/// sheet's neutral line, while `error` is a share that could not be read.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Shared {
    #[serde(default)]
    pub files: Vec<SharedFile>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub empty: bool,
    /// The words the share carried, when it carried any. **Words alone are a
    /// share**: the sheet sends them as an ordinary prompt with no upload.
    #[serde(default)]
    pub text: Option<String>,
    /// The delivery number a pushed answer carries, echoed by the page's
    /// acknowledgement. **It must survive this struct**: the channel parses
    /// the Kotlin answer into `Shared` and re-emits it, and a field dropped
    /// here is a field the page never sees - which is how the acknowledgement
    /// went silent once.
    #[serde(default)]
    pub seq: Option<u64>,
}

/// The files a share launched the app with, taken once per share.
///
/// A cold start's share is the activity's launch intent, which outlives every
/// page load; the Kotlin half answers it once and then answers nothing, so a
/// reload does not open the sheet again.
#[tauri::command]
pub async fn client_share_take(app: tauri::AppHandle) -> Result<Shared, String> {
    #[cfg(target_os = "android")]
    {
        let reader = app
            .try_state::<Arc<Reader>>()
            .ok_or_else(|| "the share plugin is not there".to_owned())?;
        return reader.take().await;
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(Shared::default())
    }
}

/// Tell the Kotlin half the page's own share listener is registered.
///
/// **A warm share is only pushed once the page says this.** The shell's
/// channel is registered at plugin setup, long before the page's `listen`,
/// and a trigger into a webview with no listener is dropped silently - so the
/// Kotlin half buffers until this arrives rather than trusting the channel.
#[tauri::command]
pub async fn client_share_ready(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let reader = app
            .try_state::<Arc<Reader>>()
            .ok_or_else(|| "the share plugin is not there".to_owned())?;
        return reader.ready().await;
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(())
    }
}

/// Acknowledge the share the page just received, so its delivery is proven.
///
/// **A push is not proof of receipt**: Tauri drops an emit into a webview with
/// no listener, so the Kotlin half keeps the share buffered until the page's
/// own listener says it arrived. A dropped push then reaches the page through
/// its next ask instead of being marked delivered and lost.
#[tauri::command]
pub async fn client_share_ack(app: tauri::AppHandle, seq: u64) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let reader = app
            .try_state::<Arc<Reader>>()
            .ok_or_else(|| "the share plugin is not there".to_owned())?;
        return reader.ack(seq).await;
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, seq);
        Ok(())
    }
}

/// The cache root the share intake copies into: `<app cache>/share`.
#[cfg(target_os = "android")]
pub(crate) fn share_cache_root(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    app.path()
        .app_cache_dir()
        .map(|base| base.join("share"))
        .map_err(|why| format!("the app's cache directory is not there: {why}"))
}

/// `path` resolved inside `root`, or a refusal naming it.
///
/// **Both sides are canonicalised**: a `..` walk or a symlink pointing out
/// resolves outside the root and is refused, however the path was spelled.
/// Only the Android command calls it in a build; a host test still pins it.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn within(
    root: &std::path::Path,
    path: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let root = root
        .canonicalize()
        .map_err(|why| format!("the share cache at {} is not there: {why}", root.display()))?;
    let path = path
        .canonicalize()
        .map_err(|why| format!("{} could not be resolved: {why}", path.display()))?;
    if path.starts_with(&root) {
        Ok(path)
    } else {
        Err(format!("{} is outside the share cache", path.display()))
    }
}

/// The Kotlin handle: the share the activity was launched with.
#[cfg(target_os = "android")]
pub struct Reader(tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
impl Reader {
    async fn take(&self) -> Result<Shared, String> {
        self.0.run_mobile_plugin_async("take", ()).await.map_err(|why| why.to_string())
    }

    async fn ready(&self) -> Result<(), String> {
        self.0.run_mobile_plugin_async::<()>("ready", ()).await.map_err(|why| why.to_string())
    }

    async fn ack(&self, seq: u64) -> Result<(), String> {
        self.0
            .run_mobile_plugin_async::<()>("ack", AckShare { seq })
            .await
            .map_err(|why| why.to_string())
    }
}

/// The delivery one acknowledgement names, field for field with `AckArgs` in
/// the Kotlin plugin.
#[cfg(target_os = "android")]
#[derive(serde::Serialize)]
struct AckShare {
    seq: u64,
}

/// The listener the Kotlin half reports a share into a running app through.
#[cfg(target_os = "android")]
#[derive(serde::Serialize)]
struct RegisterShare {
    event: &'static str,
    handler: tauri::ipc::Channel,
}

/// Register the Kotlin plugin that reads shared files, and the listener its
/// warm shares arrive on.
#[cfg(target_os = "android")]
pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new(crate::ANDROID_SHARE_PLUGIN)
        .setup(|app, api| {
            let handle = api.register_android_plugin("dev.vedhavyas.forge", "SharePlugin")?;
            let shown = app.clone();
            let channel = tauri::ipc::Channel::new(move |body| {
                if let tauri::ipc::InvokeResponseBody::Json(payload) = body {
                    match serde_json::from_str::<Shared>(&payload) {
                        Ok(shared) => push(&shown, &shared),
                        // **An answer the shell cannot read is said**: the
                        // only other trace is the sheet that never opened.
                        Err(why) => {
                            tauri_plugin_log::log::warn!("a warm share could not be read: {why}");
                        }
                    }
                }
                Ok(())
            });
            app.manage(Arc::new(Reader(handle.clone())));
            if let Err(why) = handle.run_mobile_plugin::<()>(
                "registerListener",
                RegisterShare { event: "share", handler: channel },
            ) {
                tauri_plugin_log::log::warn!("the share listener was not registered: {why}");
            }
            Ok(())
        })
        .build()
}

/// Hand a share into a running app to the page, which opens the sheet.
#[cfg(target_os = "android")]
fn push(app: &tauri::AppHandle, shared: &Shared) {
    use tauri::Emitter as _;
    // **A share the page never hears is a share lost to a ship it already
    // made**: the emit failing is said rather than discarded, because the
    // only other trace is the sheet that never opened.
    if let Err(why) = app.emit("client://share", shared) {
        tauri_plugin_log::log::warn!("a warm share was not delivered to the page: {why}");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// **The delivery number survives the channel's own parse.** The shell
    /// parses the Kotlin answer into `Shared` and re-emits it, so a field the
    /// struct does not carry is a field the page never sees - and the page's
    /// acknowledgement is built on this one.
    #[test]
    fn a_pushed_answer_keeps_its_delivery_number() {
        let parsed: Shared =
            serde_json::from_str(r#"{"files":[],"error":null,"empty":false,"seq":4}"#)
                .expect("the Kotlin answer parses");
        assert_eq!(parsed.seq, Some(4));
        let emitted = serde_json::to_value(&parsed).expect("the answer serialises");
        assert_eq!(
            emitted["seq"],
            json!(4),
            "the page cannot acknowledge a delivery it never received the number of",
        );
    }

    /// **The Kotlin half's payload parses as itself**: an absent `mime` is
    /// none, a share with no files still carries its reason, and a words-only
    /// share carries the words the sheet sends.
    #[test]
    fn the_share_payload_parses() {
        let shared: Shared = serde_json::from_value(json!({
            "files": [{ "path": "/cache/share/1/photo.jpg", "name": "photo.jpg", "size": 5 }],
            "error": null,
        }))
        .expect("the plugin's own payload");
        assert_eq!(shared.files.len(), 1);
        assert_eq!(shared.files[0].size, 5);
        assert_eq!(shared.files[0].mime, None);
        assert_eq!(shared.error, None);
        assert_eq!(shared.text, None);

        let refused: Shared =
            serde_json::from_value(json!({ "files": [], "error": "the provider refused it" }))
                .expect("a refused share");
        assert!(refused.files.is_empty());
        assert_eq!(refused.error.as_deref(), Some("the provider refused it"));
        assert!(!refused.empty, "a refusal is not a share of nothing");

        let nothing: Shared =
            serde_json::from_value(json!({ "files": [], "error": null, "empty": true }))
                .expect("a share of nothing");
        assert!(nothing.files.is_empty());
        assert_eq!(nothing.error, None);
        assert!(nothing.empty, "a SEND with no stream is its own fact");
        assert_eq!(nothing.text, None);

        let words: Shared = serde_json::from_value(json!({
            "files": [],
            "error": null,
            "empty": false,
            "text": "look at this",
        }))
        .expect("a words-only share");
        assert_eq!(words.text.as_deref(), Some("look at this"));
        assert!(!words.empty, "a share that carried words is not a share of nothing");

        let captioned: Shared = serde_json::from_value(json!({
            "files": [{ "path": "/cache/share/1/photo.jpg", "name": "photo.jpg", "size": 5 }],
            "error": null,
            "text": "a caption",
        }))
        .expect("a captioned photo");
        assert_eq!(captioned.files.len(), 1);
        assert_eq!(captioned.text.as_deref(), Some("a caption"));
    }

    /// **The words survive the channel's own parse**, as the delivery number
    /// does: a field this struct drops is a field the page never sees.
    #[test]
    fn a_pushed_words_only_share_keeps_its_text() {
        let parsed: Shared =
            serde_json::from_str(r#"{"files":[],"error":null,"empty":false,"text":"hello"}"#)
                .expect("the Kotlin answer parses");
        let emitted = serde_json::to_value(&parsed).expect("the answer serialises");
        assert_eq!(emitted["text"], json!("hello"));
    }

    /// **A page names cached copies, not any file on the machine.** A path
    /// outside the share cache resolves outside the root and is refused.
    #[test]
    fn a_path_outside_the_share_cache_is_refused() {
        let root = tempfile::tempdir().expect("a temp dir");
        let inside = root.path().join("photo.jpg");
        std::fs::write(&inside, b"x").expect("this test's own file");
        assert!(within(root.path(), &inside).is_ok(), "the copy is inside the root");

        let outside = tempfile::NamedTempFile::new().expect("a file elsewhere");
        let why = within(root.path(), outside.path()).expect_err("outside the root");
        assert!(why.contains("outside the share cache"), "{why}");
    }

    /// The page's `READ_BLOCK` value, parsed from `client/src/share/upload.ts`.
    ///
    /// Returns `None` unless exactly one `const READ_BLOCK` declaration is
    /// found and its value is a product of decimal integers.
    fn read_block_in(source: &str) -> Option<usize> {
        const MARKER: &str = "const READ_BLOCK";
        let mut parts = source.split(MARKER);
        parts.next()?;
        let rest = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let assignment = rest.trim_start().strip_prefix('=')?;
        let value = assignment.split(';').next()?.trim();
        if value.is_empty() {
            return None;
        }
        let mut product: usize = 1;
        for term in value.split('*') {
            let digits = term.trim().replace('_', "");
            let number: usize = digits.parse().ok()?;
            product = product.checked_mul(number)?;
        }
        Some(product)
    }

    /// **The page's read block and the shell's cap agree**: one block is 1 MiB
    /// served by the shell and sliced into sixteen 64 KiB frames by the page.
    #[test]
    fn the_page_and_the_shell_agree_on_the_read_block() {
        let source = include_str!("../../src/share/upload.ts");
        assert_eq!(
            source.matches("const READ_BLOCK").count(),
            1,
            "the denominator: exactly one READ_BLOCK declaration is present to parse",
        );
        let page = read_block_in(source).expect("the READ_BLOCK declaration parses");
        assert_eq!(page, READ_BLOCK, "the page's read block matches the shell's cap");
        assert_eq!(READ_BLOCK, 1024 * 1024, "the cap is 1 MiB");
        assert_eq!(READ_BLOCK, 16 * CHUNK, "one block serves sixteen 64 KiB frames");
    }

    /// **The read-block parser cannot silently parse nothing**: a missing,
    /// duplicated or unparseable declaration is refused.
    #[test]
    fn the_read_block_parser_refuses_a_missing_or_ambiguous_declaration() {
        assert_eq!(read_block_in("const OTHER = 1;"), None, "a missing declaration");
        assert_eq!(
            read_block_in("const READ_BLOCK = 1;\nconst READ_BLOCK = 2;"),
            None,
            "two declarations are ambiguous",
        );
        assert_eq!(
            read_block_in("const READ_BLOCK = 1 + 1;"),
            None,
            "an expression the parser does not read is refused"
        );
    }
}
