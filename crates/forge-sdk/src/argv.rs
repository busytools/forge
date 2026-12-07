//! Pure-function argv composition. Takes an [`Options`] and produces
//! the `Vec<String>` to pass to the `claude` subprocess. Kept separate
//! from [`transport::process`](crate::transport::process) so the
//! transport layer doesn't import MCP orchestration types.

use crate::Error;
use crate::mcp::orchestration::McpHosts;
use crate::options::{Options, PermissionMode, SdkPluginConfig, SystemPromptKind};

/// Build the subprocess argv from [`Options`], SDK's
/// `_build_command` byte-for-byte where possible. Exposed `pub` so
/// advanced callers can inspect the argv without spawning.
///
/// In-process MCP servers do not appear here: they are declared in the
/// initialize control_request's `sdkMcpServers`/`sdkMcpServerConfigs`
/// instead, and only external servers ride `--mcp-config`.
///
/// # Errors
///
/// - [`Error::McpServerNameConflict`] when one MCP server name is
///   registered more than once (repeated in-process, or both in-process and
///   external).
pub fn build_args(options: &Options) -> Result<Vec<String>, Error> {
    if let Some(name) = options.conflicting_mcp_server_name() {
        return Err(Error::McpServerNameConflict { name: name.to_owned() });
    }
    let mut args: Vec<String> = Vec::new();

    // the CLI leads every invocation with these three flags
    //.
    args.push("--output-format".into());
    args.push("stream-json".into());
    args.push("--verbose".into());

    // system_prompt - the CLI always emits one of four flag forms,
    // including an explicit
    // `--system-prompt ""` when the option is unset so the CLI
    // doesn't fall back to its builtin prompt. Match byte-for-byte.
    match options.system_prompt.as_ref() {
        None => {
            args.push("--system-prompt".into());
            args.push(String::new());
        }
        Some(SystemPromptKind::Inline(text)) => {
            args.push("--system-prompt".into());
            args.push(text.clone());
        }
        Some(SystemPromptKind::File(path)) => {
            args.push("--system-prompt-file".into());
            args.push(path.to_string_lossy().into_owned());
        }
        Some(SystemPromptKind::Preset { append, .. }) => {
            // `exclude_dynamic_sections` is delivered in the initialize
            // control_request body (client.rs), NOT on argv.
            if let Some(text) = append {
                args.push("--append-system-prompt".into());
                args.push(text.clone());
            }
        }
    }

    // --allowedTools (camelCase on the wire).
    if !options.allowed_tools.is_empty() {
        args.push("--allowedTools".into());
        args.push(options.allowed_tools.join(","));
    }

    if let Some(n) = options.max_turns {
        args.push("--max-turns".into());
        args.push(n.to_string());
    }
    if let Some(model) = &options.model {
        args.push("--model".into());
        args.push(model.clone());
    }
    if let Some(name) = &options.permission_prompt_tool_name {
        args.push("--permission-prompt-tool".into());
        args.push(name.clone());
    }
    // the CLI only emits `--permission-mode` when the caller set
    // one explicitly. We mirror that: the CLI default is already
    // `default`, so omitting the flag on the default variant avoids
    // argv drift and also lets the CLI honour any user-level override.
    if options.permission_mode != PermissionMode::Ask {
        args.push("--permission-mode".into());
        args.push(options.permission_mode.as_cli_arg().into());
    }
    if let Some(resume) = &options.resume {
        args.push("--resume".into());
        args.push(resume.clone());
    }
    if let Some(sid) = &options.session_id {
        args.push("--session-id".into());
        args.push(sid.clone());
    }

    // MCP: pass --mcp-config '<inline-json>' for EXTERNAL servers only.
    // In-process servers are declared in the initialize control_request's
    // `sdkMcpServers`/`sdkMcpServerConfigs` (the reference SDK contract);
    // an engine told about the same server through both registers it
    // twice, and the duplicate rows shadow each other - a boot dial can
    // then land on the pending row and the session runs with zero tools.
    if !options.external_mcp_servers.is_empty() {
        let hosts = McpHosts::new(Vec::new(), options.external_mcp_servers.clone());
        args.push("--mcp-config".into());
        args.push(hosts.config_argv());
    }

    for plugin in &options.plugins {
        match plugin {
            SdkPluginConfig::Local { path } => {
                args.push("--plugin-dir".into());
                args.push(path.to_string_lossy().into_owned());
            }
        }
    }

    // extra_args - arbitrary CLI flags. `None` value = bare flag.
    for (flag, maybe_val) in &options.extra_args {
        args.push(format!("--{flag}"));
        if let Some(v) = maybe_val {
            args.push(v.clone());
        }
    }

    if let Some(effort) = &options.effort {
        args.push("--effort".into());
        args.push(effort.as_cli_arg());
    }

    // Always use streaming mode with stdin (matching TypeScript SDK).
    // This allows agents and other large configs to be sent via
    // `initialize` request rather than argv.
    args.push("--input-format".into());
    args.push("stream-json".into());

    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::build_args;
    use crate::mcp::McpServerBuilder;
    use crate::options::OptionsBuilder;
    use forge_primitives::McpServerConfig;

    fn args_for(options: &crate::options::Options) -> Vec<String> {
        build_args(options).unwrap_or_else(|error| panic!("argv builds: {error}"))
    }

    /// The in-process server is declared in the initialize body
    /// (`sdkMcpServers`), never in `--mcp-config`. An engine handed the
    /// same server through both registers it twice: the duplicate rows
    /// shadow each other and the boot dial can land on the pending one,
    /// leaving the session with zero tools.
    #[test]
    fn sdk_servers_stay_out_of_the_mcp_config_flag() {
        let server = McpServerBuilder::new("forge", "0.1.0").build();
        let options = OptionsBuilder::new().mcp_server("forge", server).build();
        let args = args_for(&options);
        assert!(
            !args.iter().any(|arg| arg == "--mcp-config"),
            "no --mcp-config flag when every server is in-process: {args:?}"
        );
    }

    /// A name repeated within the in-process set is refused, not silently
    /// collapsed: one registration would shadow the other and leave a
    /// server unreachable.
    #[test]
    fn a_repeated_in_process_name_is_refused() {
        let first = McpServerBuilder::new("dup", "0.1.0").build();
        let second = McpServerBuilder::new("dup", "0.2.0").build();
        let options =
            OptionsBuilder::new().mcp_server("dup", first).mcp_server("dup", second).build();
        match build_args(&options) {
            Err(crate::Error::McpServerNameConflict { name }) => {
                assert_eq!(name, "dup", "the refusal names the repeated server");
            }
            other => panic!("a repeated in-process name must be refused, got {other:?}"),
        }
    }

    /// One name is one registration: a name declared on both sides is
    /// refused before any argv is composed.
    #[test]
    fn a_name_declared_on_both_sides_is_refused() {
        let server = McpServerBuilder::new("dup", "0.1.0").build();
        let mut options = OptionsBuilder::new().mcp_server("dup", server).build();
        options.external_mcp_servers.insert(
            "dup".to_owned(),
            McpServerConfig::Stdio {
                command: "probe".to_owned(),
                args: Vec::new(),
                env: std::collections::HashMap::default(),
            },
        );
        match build_args(&options) {
            Err(crate::Error::McpServerNameConflict { name }) => {
                assert_eq!(name, "dup", "the refusal names the conflicting server");
            }
            other => panic!("a shared name must be refused, got {other:?}"),
        }
    }

    /// External servers still ride `--mcp-config`, and an in-process
    /// server beside them must not.
    #[test]
    fn mcp_config_carries_only_external_servers() {
        let server = McpServerBuilder::new("forge", "0.1.0").build();
        let mut options = OptionsBuilder::new().mcp_server("forge", server).build();
        options.external_mcp_servers.insert(
            "external-probe".to_owned(),
            McpServerConfig::Stdio {
                command: "probe".to_owned(),
                args: Vec::new(),
                env: std::collections::HashMap::default(),
            },
        );
        options.external_mcp_servers.insert(
            "external-two".to_owned(),
            McpServerConfig::Http {
                url: "https://example.test/mcp".to_owned(),
                headers: std::collections::HashMap::default(),
            },
        );
        let args = args_for(&options);
        let at = args
            .iter()
            .position(|arg| arg == "--mcp-config")
            .expect("the external servers need the flag");
        let config = args.get(at + 1).expect("the flag carries its JSON");
        assert!(config.contains("external-probe"), "first external server present: {config}");
        assert!(config.contains("external-two"), "second external server present: {config}");
        assert!(!config.contains("forge"), "in-process server absent: {config}");
    }
}
