//! The live OpenRouter provider-routing probe (AC15): env-gated and ignored
//! by default, run through the launcher in the spec so the account token
//! arrives only in the child's environment.
//!
//! The positive arm proves the router's filters are binding - fp8 plus
//! `allow_fallbacks = false` is served by a listed fp8 host of the pinned
//! 1017 snapshot - and that one `gateway_call_served` record carries the
//! serving host and the cost. The negative arm proves a quantization no host
//! serves is the router's own refusal, naming the filter, with no
//! completed-call record. Neither arm prints the token; with
//! `FORGE_OPENROUTER_LIVE_TOKEN` unset both return early, which under
//! `--run-ignored all` is a pass.

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use forge_gateway::account::AccountKey;
use forge_gateway::binding::{DUMMY_CREDENTIAL, Registration};
use forge_gateway::forward::{FORWARD_CONNECT_TIMEOUT, FORWARD_IDLE_TIMEOUT, Gateway};
use forge_gateway::listener::{GatewayListener, RouteHandler};
use forge_gateway::selection::OrgPin;
use forge_gateway::{AccountPool, LoadingState, Provider, ProviderHost, ProviderRouting};
use forge_primitives::account::LoadedAccount;

/// The account token, passed through the child's environment only.
const TOKEN_VAR: &str = "FORGE_OPENROUTER_LIVE_TOKEN";
/// The router base; the production default applies when unset.
const BASE_VAR: &str = "FORGE_OPENROUTER_LIVE_BASE_URL";
const DEFAULT_BASE: &str = "https://openrouter.ai/api";
const ACCOUNT: &str = "OpenRouter-TM-Live";
/// The account's declared model name, which the routing block is keyed by.
const MODEL: &str = "deepseek-v4.1-flash";
/// The dated snapshot the account pins; unlike the moving alias it lists
/// endpoints, so the fp8 host set is readable.
const SLUG: &str = "deepseek/deepseek-v4.1-flash-1017";
const ORG: &str = "Busytools";
const PROJECT: &str = "forge";
const SESSION: &str = "probe";

/// The launcher's two environment values. Deliberately no `Debug`: the token
/// must never reach a panic message.
struct LiveSettings {
    token: String,
    base: String,
}

/// `None` when the token is absent or blank, which is what makes both arms a
/// pass on a machine that never runs the live probe.
fn live_settings() -> Option<LiveSettings> {
    let token = std::env::var(TOKEN_VAR).ok()?.trim().to_owned();
    if token.is_empty() {
        return None;
    }
    let base = std::env::var(BASE_VAR)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE.to_owned());
    Some(LiveSettings { token, base: base.trim_end_matches('/').to_owned() })
}

/// The host port over reqwest: the gateway builds its forward client through
/// it exactly as production does. The probe never uses the UA shell-out.
struct LiveHost;

#[async_trait::async_trait]
impl ProviderHost for LiveHost {
    fn http_client(&self, timeout: Duration) -> Result<reqwest::Client, String> {
        reqwest::Client::builder().timeout(timeout).build().map_err(|error| error.to_string())
    }

    fn streaming_http_client(
        &self,
        connect_timeout: Duration,
        idle_timeout: Duration,
    ) -> Result<reqwest::Client, String> {
        reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .read_timeout(idle_timeout)
            .build()
            .map_err(|error| error.to_string())
    }

    async fn user_agent(&self) -> Result<String, String> {
        Ok("claude-code/live-probe".to_owned())
    }
}

async fn free_port() -> Result<u16, String> {
    let probe = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| error.to_string())?;
    probe.local_addr().map(|addr| addr.port()).map_err(|error| error.to_string())
}

/// One in-process account on the live router, a bound session, and a listener
/// on a free port. Answers the session base a child would be stamped with.
async fn start_gateway(
    settings: &LiveSettings,
    routing: ProviderRouting,
) -> Result<String, String> {
    let account_env = HashMap::from([
        ("ANTHROPIC_BASE_URL".to_owned(), settings.base.clone()),
        ("ANTHROPIC_AUTH_TOKEN".to_owned(), settings.token.clone()),
    ]);
    let account = LoadedAccount {
        display_name: ACCOUNT.to_owned(),
        provider: Provider::Openrouter,
        base_url: Some(settings.base.clone()),
        models: vec![MODEL.to_owned()],
        model_aliases: HashMap::new(),
        model_slugs: HashMap::from([(MODEL.to_owned(), SLUG.to_owned())]),
        env: account_env.clone(),
    };
    let pool = Arc::new(AccountPool::new(&[account]));
    let key = AccountKey(ACCOUNT.to_owned());
    pool.set_loading(&key, LoadingState::Ready);

    let client = ProviderHost::streaming_http_client(
        &LiveHost,
        FORWARD_CONNECT_TIMEOUT,
        FORWARD_IDLE_TIMEOUT,
    )?;
    let gateway = Arc::new(Gateway::new(Arc::clone(&pool), client));
    gateway.set_org_pins([(
        ORG.to_owned(),
        OrgPin { accounts: vec![ACCOUNT.to_owned()], fallback_accounts: Vec::new() },
    )]);
    gateway.set_provider_routing(HashMap::from([(MODEL.to_owned(), routing)]));

    let port = free_port().await?;
    let listener = GatewayListener::bind(port).await.map_err(|error| error.to_string())?;
    let listener_base = listener.local_url();
    let session_base = format!("{listener_base}/{ORG}/{PROJECT}/{SESSION}");
    let handler: Arc<dyn RouteHandler> = gateway.clone();
    tokio::spawn(async move { listener.run(handler).await });

    gateway.bindings.register(
        &Registration {
            org: ORG.to_owned(),
            project: PROJECT.to_owned(),
            session: SESSION.to_owned(),
            account: key,
            provider: Provider::Openrouter,
        },
        &listener_base,
        &account_env,
    );

    Ok(session_base)
}

/// The probe request: a small streamed turn, through the gateway's own
/// routing path rather than straight at the router.
async fn post_probe(session_base: &str) -> Result<reqwest::Response, String> {
    let body = serde_json::json!({
        "model": MODEL,
        "max_tokens": 8,
        "messages": [{ "role": "user", "content": "Reply with the single word: ok" }],
        "stream": true,
    });
    reqwest::Client::new()
        .post(format!("{session_base}/v1/messages"))
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .header("anthropic-version", "2023-06-01")
        .header("user-agent", "claude-code/2.1.280")
        .header(hyper::header::AUTHORIZATION, format!("Bearer {DUMMY_CREDENTIAL}"))
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| error.to_string())
}

/// The two serving facts the stream carries, parsed from its own SSE lines.
#[derive(Default)]
struct StreamFacts {
    model: Option<String>,
    provider: Option<String>,
    cost: Option<f64>,
}

fn parse_stream_facts(body: &[u8]) -> StreamFacts {
    let mut facts = StreamFacts::default();
    for line in body.split(|byte| *byte == b'\n') {
        let Some(payload) = line.strip_prefix(b"data:") else { continue };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload) else { continue };
        match value.get("type").and_then(serde_json::Value::as_str) {
            Some("message_start") => {
                let Some(message) = value.get("message") else { continue };
                facts.model =
                    message.get("model").and_then(serde_json::Value::as_str).map(str::to_owned);
                facts.provider =
                    message.get("provider").and_then(serde_json::Value::as_str).map(str::to_owned);
            }
            Some("message_delta") => {
                let cost = value
                    .get("usage")
                    .and_then(|usage| usage.get("cost"))
                    .and_then(serde_json::Value::as_f64);
                if cost.is_some() {
                    facts.cost = cost;
                }
            }
            _ => {}
        }
    }
    facts
}

/// The listed hosts of the pinned snapshot that serve fp8: the set the
/// positive arm's observed provider must belong to.
async fn fp8_hosts(settings: &LiveSettings) -> Result<BTreeSet<String>, String> {
    let url = format!("{}/v1/models/{SLUG}/endpoints", settings.base);
    let response = reqwest::Client::new()
        .get(url)
        .header(hyper::header::AUTHORIZATION, format!("Bearer {}", settings.token))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    assert_eq!(response.status(), hyper::StatusCode::OK, "the endpoints listing reads");
    let body: serde_json::Value = response.json().await.map_err(|error| error.to_string())?;
    let endpoints = body
        .get("data")
        .and_then(|data| data.get("endpoints"))
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "the endpoints listing carries no array".to_owned())?;
    let mut hosts = BTreeSet::new();
    for endpoint in endpoints {
        let quantization = endpoint.get("quantization").and_then(serde_json::Value::as_str);
        let provider = endpoint.get("provider_name").and_then(serde_json::Value::as_str);
        if let (Some("fp8"), Some(name)) = (quantization, provider) {
            hosts.insert(name.to_owned());
        }
    }
    assert!(!hosts.is_empty(), "the pinned snapshot lists at least one fp8 host");
    Ok(hosts)
}

/// One captured record: level, target, and `name=value` fields.
type CaughtRecord = (tracing::Level, &'static str, String);

/// Every record a site emitted while the capture was installed.
#[derive(Clone, Default)]
struct Caught(Arc<Mutex<Vec<CaughtRecord>>>);

#[derive(Default)]
struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if !self.0.is_empty() {
            self.0.push(' ');
        }
        let _ = std::fmt::write(&mut self.0, format_args!("{}={value:?}", field.name()));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push((
            *event.metadata().level(),
            event.metadata().target(),
            fields.0,
        ));
    }
}

/// Signalled by every `gateway_call_served` record, so the probe waits for
/// the spawned record task instead of sleeping.
#[derive(Clone)]
struct CallRecordSignal(Arc<tokio::sync::mpsc::UnboundedSender<()>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CallRecordSignal {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.0.contains("gateway_call_served") {
            let _ = self.0.send(());
        }
    }
}

/// Install the process-wide capture and its signal. The record is emitted
/// from a task the stream spawns, so a thread-local subscriber would not see
/// it; nextest runs each test in its own process.
fn capture_call_records() -> Result<(Caught, tokio::sync::mpsc::UnboundedReceiver<()>), String> {
    use tracing_subscriber::layer::SubscriberExt;

    let caught = Caught::default();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let subscriber = tracing_subscriber::Registry::default()
        .with(caught.clone())
        .with(CallRecordSignal(Arc::new(tx)));
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|error| format!("the live probe process installs its capture once: {error}"))?;
    Ok((caught, rx))
}

/// The completed-call records the gateway emitted, by level and fields.
fn call_records(caught: &Caught) -> Vec<(tracing::Level, String)> {
    caught
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(_, target, fields)| {
            *target == "forge_gateway::forward"
                && fields.contains("event_name=\"gateway_call_served\"")
        })
        .map(|(level, _, fields)| (*level, fields.clone()))
        .collect()
}

/// AC15, positive: fp8 with no fallbacks is served by a listed fp8 host of
/// the 1017 snapshot, and the completed call logs its provider and cost.
#[tokio::test]
#[ignore = "live: spends one tiny OpenRouter call; needs FORGE_OPENROUTER_LIVE_TOKEN"]
async fn fp8_with_no_fallbacks_serves_from_an_fp8_host_and_logs_cost() {
    let Some(settings) = live_settings() else {
        println!(
            "{TOKEN_VAR} is unset; the live probe returns early (a pass under --run-ignored all)"
        );
        return;
    };
    let (caught, mut records) =
        capture_call_records().expect("the capture installs in this test process");
    let routing = ProviderRouting {
        sort: None,
        order: None,
        quantizations: Some(vec!["fp8".to_owned()]),
        allow_fallbacks: Some(false),
        require_parameters: Some(true),
    };
    let session_base =
        start_gateway(&settings, routing).await.expect("the in-process gateway starts");

    let response = post_probe(&session_base).await.expect("the gateway answers the probe");
    let status = response.status();
    let bytes = response.bytes().await.expect("the probe body reads");
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(!text.contains(settings.token.as_str()), "no response byte carries the credential");
    assert_eq!(status, hyper::StatusCode::OK, "the fp8 filter leaves routable hosts: {text}");

    let facts = parse_stream_facts(&bytes);
    let provider = facts.provider.expect("message_start names the serving host");
    let served_model = facts.model.expect("message_start names the served model");
    let cost = facts.cost.expect("message_delta carries the call's cost");

    let fp8 = fp8_hosts(&settings).await.expect("the endpoints listing is readable");
    assert!(
        fp8.contains(&provider),
        "the serving host {provider} is in the listed fp8 set {fp8:?}",
    );
    assert!(
        served_model.contains("1017"),
        "the served model names the 1017 snapshot: {served_model}",
    );
    assert!(cost > 0.0, "the completed call cost is positive: {cost}");

    tokio::time::timeout(Duration::from_secs(10), records.recv())
        .await
        .expect("the call record arrives after the stream ends")
        .expect("the capture holds its signal");
    tokio::task::yield_now().await;
    assert!(records.try_recv().is_err(), "a completed call logs exactly once");

    let captured = call_records(&caught);
    assert_eq!(captured.len(), 1, "one completed call emits one record: {captured:?}");
    let (level, fields) = &captured[0];
    assert_eq!(*level, tracing::Level::DEBUG, "a completed call is not forge's problem: {fields}");
    for needle in [
        "event_name=\"gateway_call_served\"",
        &format!("account={ACCOUNT}"),
        &format!("org={ORG}"),
        &format!("project={PROJECT}"),
        &format!("session={SESSION}"),
        &format!("requested_model={MODEL}"),
        &format!("served_model={served_model}"),
        &format!("provider={provider}"),
        "cost=Some(",
    ] {
        assert!(fields.contains(needle), "{needle} missing from {fields}");
    }
    assert!(!fields.contains("cost=None"), "the record carries the cost: {fields}");
    assert!(
        !fields.contains(settings.token.as_str()),
        "the record must never carry the credential: {fields}",
    );

    let listed = fp8.len();
    println!(
        "live probe evidence: provider={provider}; fp8 host=yes; fp8_hosts_listed={listed}; \
         served_model={served_model}; cost={cost}"
    );
    println!(
        "live probe evidence: one gateway_call_served record carries provider={provider} and \
         cost=Some({cost})"
    );
}

/// AC15, negative: a quantization no host serves is the router's own
/// refusal, and a refused request emits no completed-call record.
#[tokio::test]
#[ignore = "live: spends one tiny OpenRouter call; needs FORGE_OPENROUTER_LIVE_TOKEN"]
async fn a_quantization_no_host_serves_is_refused_by_the_router() {
    let Some(settings) = live_settings() else {
        println!(
            "{TOKEN_VAR} is unset; the live probe returns early (a pass under --run-ignored all)"
        );
        return;
    };
    let (caught, mut records) =
        capture_call_records().expect("the capture installs in this test process");
    let routing = ProviderRouting {
        sort: None,
        order: None,
        quantizations: Some(vec!["int4".to_owned()]),
        allow_fallbacks: Some(false),
        require_parameters: None,
    };
    let session_base =
        start_gateway(&settings, routing).await.expect("the in-process gateway starts");

    let response = post_probe(&session_base).await.expect("the gateway answers the probe");
    let status = response.status();
    let body = response.text().await.expect("the refusal body reads");
    assert!(!body.contains(settings.token.as_str()), "the refusal never echoes the credential");
    // The exact status is the router's to choose: the spec's direct probe
    // measured 404, and the anthropic-compatible wire answers 400 with the
    // same reason. Both are the refusal this arm pins; a served call is 2xx.
    assert!(
        status == hyper::StatusCode::BAD_REQUEST || status == hyper::StatusCode::NOT_FOUND,
        "the router refuses a quantization no host serves: {status} {body}",
    );
    let names_quantization = body.contains("quantization: int4")
        || (body.contains("failed_routing_step")
            && body.to_ascii_lowercase().contains("quantization"));
    assert!(names_quantization, "the refusal names the quantization filter: {body}");

    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(records.try_recv().is_err(), "a refused request is no completed call");
    assert!(
        call_records(&caught).is_empty(),
        "a refused request emits no gateway_call_served record",
    );

    println!("live probe evidence: router refusal status={status}");
    println!("live probe evidence: router error body={body}");
    println!("live probe evidence: no gateway_call_served record was emitted");
}
