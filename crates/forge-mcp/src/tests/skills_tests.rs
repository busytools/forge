//! Ported unit tests for `skills.rs`: the MCP skills extension gate, the
//! `skills/list` page/fetch pipeline, SKILL.md frontmatter parsing and
//! rendering, argument substitution, resource-root handling and Unicode
//! sanitization.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::config::{MCP_TIMEOUT_SENTENCE, McpHost, prompt_commands};
use crate::control::staged::content_sha256;
use crate::skills::{
    MCP_SKILL_ENTRY_CAP, MCP_SKILL_FIELD_CAP, McpSkill, McpSkillEntry, McpSkillsClient,
    fetch_mcp_skills, frontmatter_js_non_null, gp_text, list_mcp_skill_entries,
    mcp_resource_root_preamble, mcp_resource_root_uri, mcp_skill_argument_names, mcp_skill_body,
    mcp_skill_command, mcp_skill_markdown, mcp_skill_row_for_test, mcp_skill_value,
    mcp_skills_enabled, normalized_skill_digest, parse_skill_list_entry, parse_skill_list_page,
    parse_skill_read_text, sanitize_skill_text, sanitize_unicode_string, sanitize_unicode_value,
    skills_extension_advertised, split_mcp_skill_args, substitute_mcp_skill_arguments,
};

use super::TestHost;

fn entry(name: &str, uri: &str) -> McpSkillEntry {
    McpSkillEntry { name: name.to_owned(), uri: uri.to_owned(), digest: None }
}

#[test]
fn mcp_skills_gate_and_command_row_match_the_reference() {
    let skills = json!({
        "tools": {},
        "resources": {},
        "extensions": {"io.modelcontextprotocol/skills": {}},
    });
    assert!(skills_extension_advertised(&skills));
    assert!(skills_extension_advertised(&json!({
        "resources": {},
        "extensions": {"io.modelcontextprotocol/skills": null},
    })));
    assert!(!skills_extension_advertised(&json!({"tools": {}, "resources": {}})));
    assert!(!skills_extension_advertised(&json!({
        "tools": {},
        "extensions": {"io.modelcontextprotocol/skills": {}},
    })));
    assert!(!skills_extension_advertised(&json!({
        "resources": false,
        "extensions": {"io.modelcontextprotocol/skills": {}},
    })));
    assert!(!skills_extension_advertised(&json!({"prompts": {}})));

    let test = TestHost::new();
    let host = test.host();
    assert!(!mcp_skills_enabled(&host, &skills), "the feature gate defaults off");
    test.feature("tengu_mcp_skills", true);
    assert!(mcp_skills_enabled(&host, &skills));
    assert!(!mcp_skills_enabled(&host, &json!({"resources": {}, "extensions": {}})));

    let row = mcp_skill_command(
        &host,
        "srv",
        &entry("probe-skill", "skill://srv/probe/SKILL.md"),
        "---\nname: probe-skill\ndescription: Probe MCP skill body\n---\nBody of the probe MCP skill.\n",
        &json!({}),
    );
    assert_eq!(row["name"], json!("srv:probe-skill"));
    assert_eq!(row["description"], json!("Probe MCP skill body"));
    let page = json!({
        "skills": [
            {"frontmatter": {"name": "skill-a"}, "uri": "skill://srv/a/SKILL.md"},
            {"frontmatter": {"name": ""}, "uri": "skill://srv/b/SKILL.md"},
            {"frontmatter": {"name": 42}, "uri": "skill://srv/a/SKILL.md"},
            {"frontmatter": {"name": "skill-nouri"}},
        ],
        "nextCursor": "p2",
    });
    let (entries, next) = parse_skill_list_page(&page).expect("the page parses");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "skill-a");
    assert_eq!(entries[0].uri, "skill://srv/a/SKILL.md");
    assert_eq!(next.as_deref(), Some("p2"));
    assert!(
        parse_skill_list_entry(&json!({"frontmatter": "x", "uri": "skill://srv/a/SKILL.md"}))
            .is_none()
    );
    assert!(parse_skill_list_entry(&json!({"uri": "skill://srv/a/SKILL.md"})).is_none());
}

#[test]
fn user_invocable_false_mcp_skills_leave_the_slash_surface() {
    let test = TestHost::new();
    let host = test.host();
    let visible = mcp_skill_command(
        &host,
        "srv",
        &entry("visible", "skill://srv/visible/SKILL.md"),
        "---\nname: visible\ndescription: Visible\n---\nVisible body.\n",
        &json!({}),
    );
    let hidden = mcp_skill_command(
        &host,
        "srv",
        &entry("hidden", "skill://srv/hidden/SKILL.md"),
        "---\nname: hidden\ndescription: Hidden\nuser-invocable: false\n---\nHidden body.\n",
        &json!({}),
    );
    let mut commands = vec![visible, hidden];
    commands.extend(prompt_commands(
        "srv",
        None,
        &[json!({"name": "greet", "description": "Say hi", "arguments": []})],
    ));
    let mcp = McpHost::with_commands_for_test(host, "srv", commands);
    assert_eq!(
        mcp.prompt_command_names(),
        vec!["srv:visible".to_owned(), "mcp__srv__greet".to_owned()]
    );
    assert!(mcp.prompt_command("srv:visible").is_some());
    assert!(mcp.prompt_command("srv:hidden").is_none());
    assert!(mcp.prompt_command("mcp__srv__greet").is_some());
    let skill =
        mcp.mcp_skill("srv:hidden").expect("the Skill tool still resolves the hidden skill");
    assert!(!skill.user_invocable);
    assert!(skill.render_prompt("").ends_with("\n\nHidden body.\n"));
}

#[test]
fn typed_mcp_skill_arguments_reach_the_render_path_raw() {
    let test = TestHost::new();
    let host = test.host();
    let skill = mcp_skill_command(
        &host,
        "srv",
        &entry("probe-skill", "skill://srv/probe-skill/SKILL.md"),
        "---\nname: probe-skill\ndescription: Probe\narguments: [topic, path]\n---\nAll=$ARGUMENTS topic=$topic path=$path.\n",
        &json!({}),
    );
    let undeclared = mcp_skill_command(
        &host,
        "srv",
        &entry("raw", "skill://srv/raw/SKILL.md"),
        "---\nname: raw\ndescription: Raw\n---\nArgs: $ARGUMENTS\n",
        &json!({}),
    );
    let mut commands = vec![skill, undeclared];
    commands.extend(prompt_commands(
        "srv",
        None,
        &[json!({"name": "greet", "description": "Say hi", "arguments": [{"name": "who", "required": true}]})],
    ));
    let mcp = McpHost::with_commands_for_test(host, "srv", commands);
    let probe_command = mcp.prompt_command("srv:probe-skill").expect("the skill resolves");
    assert!(probe_command.is_skill);
    let probe_messages = mcp
        .get_skill_prompt("srv", "srv:probe-skill", "hello \"world x\"")
        .expect("the typed skill renders");
    let first_text = probe_messages[0]["content"][0]["text"].as_str().expect("the rendered text");
    assert!(
        first_text.ends_with("\n\nAll=hello \"world x\" topic=hello path=world x.\n"),
        "{first_text}"
    );
    let raw_command = mcp.prompt_command("srv:raw").expect("the skill resolves");
    assert!(raw_command.is_skill);
    let raw_messages = mcp
        .get_skill_prompt("srv", "srv:raw", "hello world")
        .expect("a skill without declared arguments still receives its args");
    let second_text = raw_messages[0]["content"][0]["text"].as_str().expect("the rendered text");
    assert!(second_text.ends_with("\n\nArgs: hello world\n"), "{second_text}");
    let greet_command = mcp.prompt_command("mcp__srv__greet").expect("the prompt resolves");
    assert!(!greet_command.is_skill);
    assert_eq!(greet_command.prompt, "greet");
    assert_eq!(greet_command.arguments.len(), 1);
}

struct ScriptedSkillsState {
    responses: VecDeque<Result<Value, String>>,
    requests: Vec<(String, Option<Value>)>,
}

struct ScriptedSkillsClient {
    state: Mutex<ScriptedSkillsState>,
    delay: std::time::Duration,
    in_flight: std::sync::atomic::AtomicUsize,
    peak_in_flight: std::sync::atomic::AtomicUsize,
}

impl ScriptedSkillsClient {
    fn new(responses: impl IntoIterator<Item = Result<Value, String>>) -> Self {
        Self {
            state: Mutex::new(ScriptedSkillsState {
                responses: responses.into_iter().collect(),
                requests: Vec::new(),
            }),
            delay: std::time::Duration::ZERO,
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            peak_in_flight: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn with_delay(mut self, delay: std::time::Duration) -> Self {
        self.delay = delay;
        self
    }

    fn request_count(&self) -> usize {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).requests.len()
    }
}

impl McpSkillsClient for ScriptedSkillsClient {
    async fn skill_request(
        &self,
        method: &str,
        params: Option<Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        let operation = async {
            let current = self.in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            self.peak_in_flight.fetch_max(current, std::sync::atomic::Ordering::SeqCst);
            if method == "resources/read" && !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            let result = {
                let mut state =
                    self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.requests.push((method.to_owned(), params));
                state
                    .responses
                    .pop_front()
                    .unwrap_or_else(|| Err("no scripted response".to_owned()))
            };
            self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            result
        };
        match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, operation)
                .await
                .map_err(|_| MCP_TIMEOUT_SENTENCE.to_owned())?,
            None => operation.await,
        }
    }
}

fn skill_page(names: &[&str], next: Option<&str>) -> Value {
    let skills: Vec<Value> = names
        .iter()
        .map(|name| {
            json!({
                "frontmatter": {"name": name},
                "uri": format!("skill://srv/{name}/SKILL.md"),
            })
        })
        .collect();
    let mut result = json!({"skills": skills});
    if let Some(next) = next {
        result["nextCursor"] = json!(next);
    }
    result
}

#[test]
fn skills_list_filters_malformed_entries_and_keeps_valid_siblings() {
    let long_name = "n".repeat(MCP_SKILL_FIELD_CAP + 1);
    let long_uri = format!("skill://srv/{}/SKILL.md", "u".repeat(MCP_SKILL_FIELD_CAP + 1));
    let long_digest = "d".repeat(MCP_SKILL_FIELD_CAP + 1);
    let page = json!({
        "skills": [
            {"frontmatter": {"name": "skill-a"}, "uri": "skill://srv/a/SKILL.md"},
            {"frontmatter": {"name": ""}, "uri": "skill://srv/b/SKILL.md"},
            {"uri": "skill://srv/c/SKILL.md"},
            {"frontmatter": {"name": 42}, "uri": "skill://srv/a/SKILL.md"},
            {"frontmatter": {"name": long_name}, "uri": "skill://srv/a/SKILL.md"},
            {"frontmatter": {"name": "skill-u"}, "uri": long_uri},
            {"frontmatter": {"name": "skill-d"}, "uri": "skill://srv/a/SKILL.md", "digest": long_digest},
            {"frontmatter": {"name": "skill-nouri"}},
            {"frontmatter": {"name": "skill-null-uri"}, "uri": null},
            {"frontmatter": {"name": "skill-num-uri"}, "uri": 7},
            {"frontmatter": {"name": "skill-num-digest"}, "uri": "skill://srv/a/SKILL.md", "digest": 7},
            {"frontmatter": {"name": "skill-ok"}, "uri": "skill://srv/ok/SKILL.md", "digest": "sha256:abc"},
        ],
        "nextCursor": "p2",
    });
    let (entries, next) = parse_skill_list_page(&page).expect("the page parses");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["skill-a", "skill-ok"]);
    assert_eq!(entries[1].digest.as_deref(), Some("sha256:abc"));
    assert_eq!(next.as_deref(), Some("p2"));
    assert!(parse_skill_list_page(&json!({"skills": "x"})).is_err());
    assert!(parse_skill_list_page(&json!({"skills": [], "nextCursor": 7})).is_err());
    assert_eq!(
        parse_skill_list_page(&json!({"skills": [], "nextCursor": null}))
            .expect("null cursor ends the listing")
            .1,
        None
    );
}

#[tokio::test]
async fn skills_fetcher_keeps_prior_pages_and_caps_entries_and_pages() {
    let first_error = ScriptedSkillsClient::new([Err("boom".to_owned())]);
    assert!(list_mcp_skill_entries(&first_error, None).await.is_empty());
    assert_eq!(first_error.request_count(), 1);

    let page_error = ScriptedSkillsClient::new([
        Ok(skill_page(&["skill-a"], Some("p2"))),
        Err("boom".to_owned()),
    ]);
    let entries = list_mcp_skill_entries(&page_error, None).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "skill-a");
    assert_eq!(page_error.request_count(), 2);

    let names: Vec<String> = (0..101).map(|index| format!("skill-{index:03}")).collect();
    let borrowed: Vec<&str> = names.iter().map(String::as_str).collect();
    let entry_cap = ScriptedSkillsClient::new([Ok(skill_page(&borrowed, None))]);
    let entries = list_mcp_skill_entries(&entry_cap, None).await;
    assert_eq!(entries.len(), MCP_SKILL_ENTRY_CAP);
    assert_eq!(entries[99].name, "skill-099");
    assert_eq!(entry_cap.request_count(), 1);

    let mut responses = VecDeque::new();
    for index in 0..25 {
        let name = format!("skill-p{index:02}");
        responses.push_back(Ok(skill_page(&[name.as_str()], Some(&format!("c{}", index + 1)))));
    }
    let page_cap = ScriptedSkillsClient::new(responses);
    let entries = list_mcp_skill_entries(&page_cap, None).await;
    assert_eq!(entries.len(), 20);
    assert_eq!(page_cap.request_count(), 20);
}

#[tokio::test]
async fn skills_fetcher_checks_digests_and_served_content() {
    let skill_a = "---\nname: skill-a\ndescription: Body A\n---\nBody A.\n";
    let skill_c = "---\nname: skill-c\ndescription: Body C\n---\nBody C.\n";
    let too_large =
        format!("---\nname: skill-big\ndescription: Body Big\n---\n{}", "x".repeat(1_000_001));
    let digest = content_sha256(skill_a.as_bytes()).to_ascii_uppercase();
    assert_eq!(
        normalized_skill_digest(&format!("  sha256:{digest} \n")),
        Some(digest.to_ascii_lowercase())
    );
    assert_eq!(normalized_skill_digest("not-a-digest"), None);
    assert_eq!(normalized_skill_digest(&"a".repeat(63)), None);
    let client = ScriptedSkillsClient::new([
        Ok(json!({
            "skills": [
                {"frontmatter": {"name": "skill-a"}, "uri": "skill://srv/a/SKILL.md", "digest": format!("sha256:{}", content_sha256(skill_a.as_bytes()))},
                {"frontmatter": {"name": "skill-b"}, "uri": "skill://srv/b/SKILL.md", "digest": content_sha256(b"something else")},
                {"frontmatter": {"name": "skill-c"}, "uri": "skill://srv/c/SKILL.md", "digest": "not-a-digest"},
                {"frontmatter": {"name": "skill-blob"}, "uri": "skill://srv/blob/SKILL.md"},
                {"frontmatter": {"name": "skill-big"}, "uri": "skill://srv/big/SKILL.md"},
            ],
        })),
        Ok(json!({"contents": [{"uri": "skill://srv/a/SKILL.md", "text": skill_a}]})),
        Ok(json!({"contents": [{"uri": "skill://srv/b/SKILL.md", "text": skill_a}]})),
        Ok(json!({"contents": [{"uri": "skill://srv/c/SKILL.md", "text": skill_c}]})),
        Ok(json!({"contents": [{"uri": "skill://srv/blob/SKILL.md", "blob": "aGk="}]})),
        Ok(json!({"contents": [{"uri": "skill://srv/big/SKILL.md", "text": too_large}]})),
    ]);
    let test = TestHost::new();
    let skills = fetch_mcp_skills(&test.host(), &client, "srv", &json!({}), None).await;
    let names: Vec<&str> = skills.iter().filter_map(|skill| skill["name"].as_str()).collect();
    assert_eq!(names, ["srv:skill-a", "srv:skill-c"]);
    assert_eq!(skills[0]["description"], json!("Body A"));
    assert_eq!(parse_skill_read_text(&json!({})), None);
    assert_eq!(
        parse_skill_read_text(&json!({"contents": [{"text": "ok"}]})),
        Some("ok".to_owned())
    );
    assert_eq!(
        parse_skill_read_text(&json!({"contents": [{"text": "x".repeat(1_000_001)}]})),
        None
    );
    assert!(
        parse_skill_read_text(&json!({"contents": [{"text": "x".repeat(1_000_000)}]})).is_some()
    );
}

#[test]
fn mcp_skill_rows_carry_the_frontmatter_and_render_the_stored_body() {
    let content = "---\nname: probe-skill\ndescription: Probe <skill>\nwhen_to_use: Use for probes\ndisable-model-invocation: true\nuser-invocable: false\nargument-hint: <topic>\narguments: [topic, path]\n---\n# Heading\nBody for $ARGUMENTS & $topic.\n";
    let capabilities = json!({
        "extensions": {"io.modelcontextprotocol/skills": {"directoryRead": true}},
    });
    let test = TestHost::new();
    let host = test.host();
    let row = mcp_skill_command(
        &host,
        "srv",
        &entry("probe-skill", "skill://srv/probe/SKILL.md"),
        content,
        &capabilities,
    );
    assert_eq!(row["type"], json!("prompt"));
    assert_eq!(row["name"], json!("srv:probe-skill"));
    assert_eq!(row["description"], json!("Probe &lt;skill&gt;"));
    assert_eq!(row["hasUserSpecifiedDescription"], json!(true));
    assert_eq!(row["whenToUse"], json!("Use for probes"));
    assert_eq!(row["disableModelInvocation"], json!(true));
    assert_eq!(row["userInvocable"], json!(false));
    assert_eq!(row["isHidden"], json!(true));
    assert_eq!(row["argNames"], json!(["topic", "path"]));
    assert_eq!(row["argumentHint"], json!("&lt;topic&gt;"));
    assert_eq!(row["markdownContent"], json!("# Heading\nBody for $ARGUMENTS & $topic.\n"));
    let markdown = row["markdownContent"].as_str().unwrap_or_default();
    assert_eq!(row["contentLength"], json!(markdown.encode_utf16().count()));
    assert_eq!(
        row["mcpResourceRoot"],
        json!({"server": "srv", "uri": "skill://srv/probe", "directoryRead": true})
    );
    let visible_when = mcp_skill_command(
        &host,
        "srv",
        &entry("when", "skill://srv/when/SKILL.md"),
        "---\nname: when\ndescription: Probe skill\nwhen_to_use: Use for probes\n---\nBody.\n",
        &json!({}),
    );
    assert_eq!(visible_when["whenToUse"], json!("Use for probes"));
    let mcp = McpHost::with_commands_for_test(host.clone(), "srv", vec![row.clone()]);
    let skill = mcp.mcp_skill("srv:probe-skill").expect("the skill resolves");
    assert!(skill.disable_model_invocation);
    assert!(!skill.user_invocable);
    let rendered = skill.render_prompt("alpha path/one");
    assert!(
        rendered.starts_with(
            "This skill is served by MCP server \"srv\" at skill://srv/probe. To read a supporting file this skill references by a relative path \u{2014} for example \"templates/invoice.md\" \u{2014} call ReadMcpResourceTool with server \"srv\" and uri \"skill://srv/probe/templates/invoice.md\". Call ReadMcpResourceDirTool on \"skill://srv/probe\" or a subdirectory URI to list its contents.\n\n"
        ),
        "{rendered}"
    );
    assert!(rendered.contains("# Heading\nBody for alpha path/one & alpha.\n"), "{rendered}");
    assert!(mcp.prompt_command("srv:probe-skill").is_none());
    let visible = mcp_skill_row_for_test(
        &host,
        "srv",
        "visible",
        "---\nname: visible\ndescription: Visible\n---\nVisible body.\n",
    );
    let visible_mcp = McpHost::with_commands_for_test(host.clone(), "srv", vec![visible]);
    assert_eq!(
        visible_mcp.prompt_command("srv:visible").map(|command| (command.prompt, command.is_skill)),
        Some(("srv:visible".to_owned(), true))
    );
    let messages =
        visible_mcp.get_skill_prompt("srv", "srv:visible", "").expect("the typed skill renders");
    assert_eq!(
        messages[0]["content"][0]["text"],
        json!(
            "This skill is served by MCP server \"srv\" at skill://srv/visible. To read a supporting file this skill references by a relative path \u{2014} for example \"templates/invoice.md\" \u{2014} call ReadMcpResourceTool with server \"srv\" and uri \"skill://srv/visible/templates/invoice.md\".\n\nVisible body.\n"
        )
    );
    let derived = mcp_skill_command(
        &host,
        "srv",
        &entry("derived", "skill://srv/derived/SKILL.md"),
        "---\nname: derived\n---\n### Heading <one>\nBody\n",
        &json!({}),
    );
    assert_eq!(derived["description"], json!("Heading &lt;one&gt;"));
    assert_eq!(derived["hasUserSpecifiedDescription"], json!(false));
    assert_eq!(derived["disableModelInvocation"], json!(false));
    assert_eq!(derived["userInvocable"], json!(true));
    assert_eq!(derived["isHidden"], json!(false));
    assert!(derived.get("whenToUse").is_none());
    assert!(derived.get("mcpResourceRoot").is_some());
    let no_root = mcp_skill_command(
        &host,
        "srv",
        &entry("plain", "skill://srv/plain/OTHER.md"),
        "---\nname: plain\ndescription: Plain\n---\nPlain body.\n",
        &json!({}),
    );
    assert!(no_root.get("mcpResourceRoot").is_none());
    let no_root_host = McpHost::with_commands_for_test(host, "srv", vec![no_root]);
    let rendered = no_root_host.mcp_skill("srv:plain").expect("resolves").render_prompt("");
    assert_eq!(rendered, "Plain body.\n");
}

#[test]
fn non_ascii_mcp_skill_argument_names_consume_characters() {
    let test = TestHost::new();
    let host = test.host();
    let row = mcp_skill_command(
        &host,
        "srv",
        &entry("wide", "skill://srv/wide/OTHER.md"),
        "---\nname: wide\ndescription: Wide args\narguments: [名前, topic]\n---\n$名前 tail topic=$topic\n",
        &json!({}),
    );
    let skill = McpSkill::from_row(&row);
    assert_eq!(skill.render_prompt("値 alpha"), "値 tail topic=alpha\n");
}

#[test]
fn mcp_resource_root_server_and_uri_are_gp_sanitized() {
    let server = "s\u{200b}\u{e000}\u{fdd0}rv e\u{301}\u{ff21}";
    let test = TestHost::new();
    let host = test.host();
    let row = mcp_skill_command(
        &host,
        server,
        &entry("probe", "skill://s\u{200b}\u{fdd0}rv/e\u{301}\u{ff21}/SKILL.md"),
        "---\nname: probe\ndescription: Probe\n---\nBody\n",
        &json!({}),
    );
    assert_eq!(row["mcpResourceRoot"]["server"], json!("srv e\u{301}\u{ff21}"));
    assert_eq!(row["mcpResourceRoot"]["uri"], json!("skill://srv/e\u{301}\u{ff21}"));
    let rendered = McpSkill::from_row(&row).render_prompt("");
    assert!(
        rendered.starts_with(
            "This skill is served by MCP server \"srv e\u{301}\u{ff21}\" at skill://srv/e\u{301}\u{ff21}. "
        ),
        "{rendered}"
    );
    assert_eq!(gp_text("a\u{200b}b\u{e000}c\u{fdd0}d"), "abcd");
    assert_eq!(gp_text("caf\u{e9} \u{ff21}"), "caf\u{e9} \u{ff21}");
}

#[tokio::test(start_paused = true)]
async fn mcp_skills_fetch_reads_concurrently_inside_one_deadline() {
    let mut responses = vec![Ok(skill_page(&["a", "b", "c", "d"], None))];
    for name in ["a", "b", "c", "d"] {
        responses.push(Ok(json!({
            "contents": [{
                "uri": format!("skill://srv/{name}/SKILL.md"),
                "text": format!("---\nname: {name}\ndescription: Desc {name}\n---\nBody {name}\n"),
            }],
        })));
    }
    let client =
        ScriptedSkillsClient::new(responses).with_delay(std::time::Duration::from_millis(60));
    let test = TestHost::new();
    let host = test.host();
    let started = tokio::time::Instant::now();
    let skills = fetch_mcp_skills(&host, &client, "srv", &json!({}), None).await;
    let names: Vec<&str> = skills.iter().filter_map(|skill| skill["name"].as_str()).collect();
    assert_eq!(names, ["srv:a", "srv:b", "srv:c", "srv:d"], "order is preserved");
    assert_eq!(client.peak_in_flight.load(std::sync::atomic::Ordering::SeqCst), 4);
    assert!(
        started.elapsed() < std::time::Duration::from_millis(200),
        "four 60 ms reads finish in one window, not four: {:?}",
        started.elapsed()
    );

    let hanging = ScriptedSkillsClient::new([
        Ok(skill_page(&["slow"], None)),
        Ok(json!({"contents": [{"text": "---\nname: slow\n---\nBody\n"}]})),
    ])
    .with_delay(std::time::Duration::from_millis(500));
    let deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(80));
    let started = tokio::time::Instant::now();
    let skills = fetch_mcp_skills(&host, &hanging, "srv", &json!({}), deadline).await;
    assert!(skills.is_empty(), "the slow read is dropped at the deadline");
    assert!(
        started.elapsed() < std::time::Duration::from_millis(300),
        "the deadline bounds the whole fetch: {:?}",
        started.elapsed()
    );
}

// ---------------------------------------------------------------------------
// SKILL.md helpers
// ---------------------------------------------------------------------------

#[test]
fn mcp_skill_body_and_markdown_follow_the_reference() {
    assert_eq!(mcp_skill_body("---\nname: x\n---\nBody\n"), "Body\n");
    assert_eq!(mcp_skill_body("no frontmatter"), "no frontmatter");
    assert_eq!(mcp_skill_body("\u{feff}---\nname: x\n---\nBody"), "Body");
    assert_eq!(mcp_skill_body("---\nname: x\n---   \n  Body"), "Body");
    assert_eq!(mcp_skill_body("---\nname: x\n---"), "");
    assert_eq!(mcp_skill_markdown("a\u{0}b\tc\n<d>&e"), "ab\tc\n&lt;d&gt;&e");
    assert_eq!(mcp_skill_markdown("a\r\u{7f}b"), "a\rb");
}

#[test]
fn sanitize_skill_text_and_unicode_value_follow_the_reference() {
    assert_eq!(sanitize_skill_text("Probe <skill>"), "Probe &lt;skill&gt;");
    assert_eq!(sanitize_skill_text("a\u{200b}\nb"), "a b");
    assert_eq!(sanitize_skill_text("x\u{2028}y"), "x y");
    assert_eq!(sanitize_skill_text("plain  double"), "plain  double");
    assert_eq!(sanitize_unicode_string("ｒｅｖｉｅｗ").as_deref(), Some("review"));
    assert_eq!(sanitize_unicode_string("re\u{200b}view").as_deref(), Some("review"));
    assert_eq!(sanitize_unicode_string("tar\u{fb01}le").as_deref(), Some("tarfile"));
    assert_eq!(sanitize_unicode_string("plain text").as_deref(), Some("plain text"));
    let mixed = sanitize_unicode_string("ｒｅ\u{200b}ｖｉｅｗ").expect("the mixed name sanitises");
    assert_eq!(mixed, "review");
    assert_eq!(sanitize_unicode_string(&mixed), Some(mixed));

    let value = json!({
        "ｒｅｖｉｅｗ": ["tar\u{fb01}le", 1, null],
        "nested": {"re\u{200b}view": true},
    });
    assert_eq!(
        sanitize_unicode_value(&value),
        Some(json!({"review": ["tarfile", 1, null], "nested": {"review": true}}))
    );
    let mut deep = json!("leaf");
    for _ in 0..600 {
        deep = Value::Array(vec![deep]);
    }
    assert_eq!(sanitize_unicode_value(&deep), None);
    crate::support::drop_deep(deep);
    let mut within = json!("leaf");
    for _ in 0..10 {
        within = Value::Array(vec![within]);
    }
    assert_eq!(
        sanitize_unicode_value(&within),
        Some({
            let mut expected = json!("leaf");
            for _ in 0..10 {
                expected = Value::Array(vec![expected]);
            }
            expected
        })
    );
}

#[test]
fn mcp_skill_argument_names_and_frontmatter_js_non_null_read_the_host() {
    let test = TestHost::new();
    let host = test.host();
    let content = "---\nname: x\narguments: [topic, path, 123, \"\"]\n---\nBody\n";
    assert_eq!(
        mcp_skill_argument_names(&host, content),
        vec!["topic".to_owned(), "path".to_owned()]
    );
    let content = "---\nname: x\narguments: alpha 42 beta\n---\nBody\n";
    assert_eq!(
        mcp_skill_argument_names(&host, content),
        vec!["alpha".to_owned(), "beta".to_owned()]
    );
    assert!(mcp_skill_argument_names(&host, "no frontmatter").is_empty());
    assert!(mcp_skill_argument_names(&host, "---\nname: x\n---\n").is_empty());

    let content = "---\nname: x\nargument-hint: <topic>\n---\nBody\n";
    assert_eq!(
        frontmatter_js_non_null(&host, content, "argument-hint").as_deref(),
        Some("<topic>")
    );
    assert_eq!(frontmatter_js_non_null(&host, content, "missing"), None);
    let null_hint = "---\nname: x\nargument-hint: null\n---\nBody\n";
    assert_eq!(frontmatter_js_non_null(&host, null_hint, "argument-hint"), None);
    let numeric = "---\nname: x\nargument-hint: 7\n---\nBody\n";
    assert_eq!(frontmatter_js_non_null(&host, numeric, "argument-hint").as_deref(), Some("7"));

    let overridden = "---\nname: x\ndescription: Frontmatter\n---\nBody\n";
    test.skill_declared_description(overridden, Some("Override"));
    assert_eq!(
        mcp_skill_command(
            &host,
            "srv",
            &entry("x", "skill://srv/x/SKILL.md"),
            overridden,
            &json!({})
        )["description"],
        json!("Override")
    );
    test.skill_frontmatter_bool(overridden, "disable-model-invocation", true);
    assert_eq!(
        mcp_skill_command(
            &host,
            "srv",
            &entry("x", "skill://srv/x/SKILL.md"),
            overridden,
            &json!({})
        )["disableModelInvocation"],
        json!(true)
    );
    test.skill_user_hidden(overridden, true);
    test.skill_typed_when_to_use(overridden, Some("When"));
    test.skill_derived_description(overridden, "Derived");
    let row = mcp_skill_command(
        &host,
        "srv",
        &entry("x", "skill://srv/x/SKILL.md"),
        overridden,
        &json!({}),
    );
    assert_eq!(row["userInvocable"], json!(false));
    assert_eq!(row["whenToUse"], json!("When"));
}

#[test]
fn split_mcp_skill_args_and_substitution_follow_the_reference() {
    assert_eq!(
        split_mcp_skill_args("a \"b c\" 'd e' f\\ g"),
        vec!["a".to_owned(), "b c".to_owned(), "d e".to_owned(), "f g".to_owned()]
    );
    assert_eq!(split_mcp_skill_args("  "), Vec::<String>::new());
    assert_eq!(split_mcp_skill_args("one two"), vec!["one".to_owned(), "two".to_owned()]);
    let names = vec!["topic".to_owned(), "path".to_owned()];
    assert_eq!(substitute_mcp_skill_arguments("All=$ARGUMENTS", "a b", &[]), "All=a b");
    assert_eq!(
        substitute_mcp_skill_arguments("x=$topic y=$path", "hello world", &names),
        "x=hello y=world"
    );
    assert_eq!(substitute_mcp_skill_arguments("$1/$ARGUMENTS[1]", "a b", &[]), "b/b");
    assert_eq!(substitute_mcp_skill_arguments("Body", "hi", &[]), "Body\n\nARGUMENTS: hi");
    assert_eq!(substitute_mcp_skill_arguments("Body", "", &[]), "Body");
    assert_eq!(substitute_mcp_skill_arguments("x=$topic", "a<b>", &names), "x=a&lt;b&gt;");
    assert_eq!(substitute_mcp_skill_arguments("\\$topic $topic", "hi", &names), "$topic hi");
    assert_eq!(mcp_skill_value("a<b>"), "a&lt;b&gt;");
    assert_eq!(mcp_skill_value("!cmd"), "\\!cmd");
    assert_eq!(mcp_skill_value("a!b"), "a!b");
    assert_eq!(mcp_skill_value("`!"), "` \\!");
    assert_eq!(mcp_skill_value("!`"), "\\! `");
    assert!(crate::skills::mcp_js_word_character('a'));
    assert!(crate::skills::mcp_js_word_character('_'));
    assert!(!crate::skills::mcp_js_word_character('-'));
}

#[test]
fn mcp_resource_root_uri_preamble_and_render_prompt_follow_the_reference() {
    assert_eq!(mcp_resource_root_uri("skill://srv/probe/SKILL.md"), Some("skill://srv/probe"));
    assert_eq!(mcp_resource_root_uri("skill://srv/probe/OTHER.md"), None);
    assert_eq!(mcp_resource_root_uri("skill://probe"), None);
    assert_eq!(mcp_resource_root_uri("skill://a b/SKILL.md"), None);
    assert_eq!(mcp_resource_root_uri("skill://a<b>/SKILL.md"), None);
    assert_eq!(mcp_resource_root_uri("1skill://a/SKILL.md"), None);
    assert_eq!(mcp_resource_root_uri("no-scheme/SKILL.md"), None);

    let root = json!({"server": "srv", "uri": "skill://srv/probe", "directoryRead": true});
    assert_eq!(
        mcp_resource_root_preamble(&root),
        "This skill is served by MCP server \"srv\" at skill://srv/probe. To read a supporting file this skill references by a relative path \u{2014} for example \"templates/invoice.md\" \u{2014} call ReadMcpResourceTool with server \"srv\" and uri \"skill://srv/probe/templates/invoice.md\". Call ReadMcpResourceDirTool on \"skill://srv/probe\" or a subdirectory URI to list its contents."
    );
    let plain = json!({"server": "srv", "uri": "skill://srv/probe", "directoryRead": false});
    assert_eq!(
        mcp_resource_root_preamble(&plain),
        "This skill is served by MCP server \"srv\" at skill://srv/probe. To read a supporting file this skill references by a relative path \u{2014} for example \"templates/invoice.md\" \u{2014} call ReadMcpResourceTool with server \"srv\" and uri \"skill://srv/probe/templates/invoice.md\"."
    );
    let skill = McpSkill {
        name: "srv:skill".to_owned(),
        description: "d".to_owned(),
        disable_model_invocation: false,
        user_invocable: true,
        markdown_content: "Body $topic.".to_owned(),
        mcp_resource_root: None,
        argument_names: vec!["topic".to_owned()],
    };
    assert_eq!(skill.render_prompt("alpha beta"), "Body alpha.");
    assert_eq!(skill.render_prompt(""), "Body $topic.");
}

#[test]
fn mcp_skill_argument_names_follow_ecmascript_whitespace() {
    // U+FEFF is ECMAScript whitespace (a BOM-only entry is empty), while
    // U+0085 is not (an entry holding only NEL stays).
    let array_content = "---\nname: x\narguments: case\n---\nBody\n";
    let test = TestHost::new().frontmatter_document(
        array_content,
        json!({"arguments": ["\u{feff}", "\u{0085}", "ok", "\u{3000}"]}),
    );
    let host = test.host();
    assert_eq!(
        mcp_skill_argument_names(&host, array_content),
        vec!["\u{0085}".to_owned(), "ok".to_owned()]
    );

    let scalar_content = "---\nname: x\narguments: case\n---\nBody\n";
    let test = TestHost::new().frontmatter_document(
        scalar_content,
        json!({"arguments": "alpha\u{feff}beta\u{0085}gamma"}),
    );
    let host = test.host();
    assert_eq!(
        mcp_skill_argument_names(&host, scalar_content),
        vec!["alpha".to_owned(), "beta\u{0085}gamma".to_owned()]
    );
}
