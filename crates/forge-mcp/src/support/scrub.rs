//! The scrub value scanners: the reference's `Rv` credential detector, the
//! `bNn`/`mn` secret-name chain, `Xi`'s GOFLAGS scanner and `tPt`'s
//! define-token scanner, moved from the claude-headless port.
//!
//! The reference's patterns use lookahead and a backreference, which the
//! `regex` crate cannot express; `fancy-regex` runs the transcribed patterns
//! verbatim. The scans run on a handful of environment values at startup, so
//! the engine's cost is irrelevant here.
//!
//! `_Er(name, value)` is the entry point: `tPt` decides for the Java/Maven
//! tool variables and GOFLAGS, and `Rv` covers every other value.

use std::sync::OnceLock;

use fancy_regex::Regex;

/// A transcribed reference pattern, compiled once. A pattern that fails to
/// compile (impossible for the constant table) reads as no match.
struct Matcher {
    pattern: &'static str,
    regex: OnceLock<Option<Regex>>,
}

impl Matcher {
    const fn new(pattern: &'static str) -> Self {
        Self { pattern, regex: OnceLock::new() }
    }

    fn compiled(&self) -> Option<&Regex> {
        self.regex.get_or_init(|| Regex::new(self.pattern).ok()).as_ref()
    }

    fn is_match(&self, text: &str) -> bool {
        self.compiled().is_some_and(|regex| regex.is_match(text).unwrap_or(false))
    }
}

/// `Ce`: the value cap the credential detector and the scanners read. The
/// reference measures JavaScript string length, i.e. UTF-16 code units, so an
/// astral character counts twice.
const VALUE_CAP: usize = 8192;

/// The JavaScript `string.length` of `value`, in UTF-16 code units.
fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `value.length > Ce`, shared by the value scanners in this module.
pub(crate) fn over_value_cap(value: &str) -> bool {
    utf16_len(value) > VALUE_CAP
}

/// The reference's `value.slice(0, Ce)`: the longest prefix that fits in `Ce`
/// UTF-16 code units. A cut that would split a surrogate pair stops before
/// that character instead, since a Rust `str` cannot hold a lone surrogate.
fn cap_value(value: &str) -> &str {
    if !over_value_cap(value) {
        return value;
    }
    let mut units = 0usize;
    for (index, ch) in value.char_indices() {
        let width = ch.len_utf16();
        if units + width > VALUE_CAP {
            return &value[..index];
        }
        units += width;
    }
    value
}

/// `Rv`: a value that carries a credential. Transcribed from the reference;
/// the cap applies before the scan, and a `jobserver-auth` hint is not a
/// secret.
static BARE_USERINFO: Matcher = Matcher::new(r"^[^\s/@:]+:(?!/\/)(?![\\/])[^\s@]*@[^\s/@]+");
static SONAR_LOGIN: Matcher = Matcher::new(r#"["']?sonar\.login["']?\s*[:=]\s*["']?[^\s"',}]{8,}"#);
static PRIVATE_KEY: Matcher = Matcher::new(r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----");
static WEBHOOK: Matcher = Matcher::new(
    r"https://(?:hooks\.slack\.com/(?:services|workflows|triggers)/|(?:ptb\.|canary\.)?discord(?:app)?\.com/api/webhooks/[0-9]+/|[A-Za-z0-9_.-]+\.webhook\.office\.com/webhookb2/)[A-Za-z0-9/@.~_-]{16,}",
);
static AUTHORIZATION: Matcher =
    Matcher::new(r#"\bauthorization\s*[:=]\s*["']?[a-z][a-z0-9_-]*\s+[A-Za-z0-9._~+/=-]{8,}"#);
static TOKEN_PAIR: Matcher = Matcher::new(
    r"\b(?:[Tt]oken|TOKEN)\s+(?=[A-Za-z0-9_~+=-]*[0-9])(?=[A-Za-z0-9_~+=-]*[A-Z])(?=([A-Za-z0-9_~+=-]{20,}))\1(?![\/.])",
);
static BEARER: Matcher = Matcher::new(
    r"\b(?:Bearer|Basic)\s+(?=[A-Za-z._~+/=-]*[0-9]|(?:[A-Za-z0-9._~+/=-]*?[a-z][A-Z](?![a-z])){2}|[A-Za-z0-9.-]*[_~+/=])[A-Za-z0-9._~+/=-]{8,}",
);
static ASSIGNED_SECRET: Matcher = Matcher::new(
    r#"(?i)(?:(?:^|[;&?#,{]|\/:)\s*|\s)["']?(?!-*jobserver-auth\s*[=:])(?:[a-z0-9_.-]{0,64}(?:password|passwd|pwd|secret|token|(?:account|access|api|private|subscription)[-_]?key|signature|sig|credential)|[a-z0-9_.-]{0,63}[_.-]auth)["']?\s*[=:]\s*["']?(?!(?:true|false|none|null|yes|no|on|off|enabled|disabled|required|optional)(?:$|[;&,\s"']))[^;&,\s"']+"#,
);
static TOKEN_PREFIX: Matcher =
    Matcher::new(r"^(?:gh[opusr]_|github_pat_|glpat-|xox[abpr]-|sk-|pk-|AKIA|eyJ|ya29\.|npm_)");
static PURL: Matcher = Matcher::new(
    r"^(?:[\w.-]+(?::[\w.-]+)?@sha(?:256|384|512):[0-9a-f]{32,}|npm:(?:@[\w.-]+/)?[\w.-]+@[\w.^~<>=*|+-]*|[a-z_][\w.-]*:[\w.-]+:v?[0-9][\w.+\[\](),-]*@(?:jar|war|ear|aar|apk|aab|pom|zip|tar|tgz|module|klib|exe|dll|so|dylib)?)$",
);
static HOST_PORT: Matcher = Matcher::new(
    r"^(?:localhost|[a-z0-9_-]+(?:\.[a-z0-9_-]+)*\.(?=[a-z0-9-]*[a-z])[a-z0-9-]+|[a-z0-9_.-]+(?=:[0-9]+(?:[/?#]|$))|[0-9]{1,3}(?:\.[0-9]{1,3}){3}|\[[0-9a-f:.]+\])(?::[0-9]+)?(?:[/?#]|$)",
);
static HOST_ONLY: Matcher = Matcher::new(
    r"^(?:(?=[a-z0-9._-]*[a-z])[a-z0-9._-]+|[0-9]{1,3}(?:\.[0-9]{1,3}){3}|\[[0-9a-f:.]+\])(?::[0-9]+)?(?:[/?#]|$)",
);
static USERINFO_PORT: Matcher = Matcher::new(r"^([a-z0-9_-]+(?:\.[a-z0-9_-]+)*):[0-9]+([/?#].*)$");

/// `Bi`: a token prefix or a long enough mixed alphanumeric run.
fn token_shaped(value: &str) -> bool {
    if TOKEN_PREFIX.is_match(value) {
        return true;
    }
    value.chars().count() >= 20
        && value.chars().any(|ch| ch.is_ascii_digit())
        && value.chars().any(|ch| ch.is_ascii_alphabetic())
}

/// `Xt(host, rest)`: `host:port` where the rest looks like a credential
/// rather than a path.
fn host_port_with_secret(host: &str, rest: &str) -> bool {
    let Some(captures) =
        USERINFO_PORT.compiled().and_then(|regex| regex.captures(host).ok().flatten())
    else {
        return false;
    };
    let tail = captures.get(2).map_or("", |found| found.as_str());
    if tail.contains(['?', '#', '&']) {
        return true;
    }
    if HOST_PORT.is_match(rest) {
        return false;
    }
    if host.ends_with('/') {
        return true;
    }
    if VERSIONISH.is_match(rest) {
        return true;
    }
    !HOST_ONLY.is_match(rest)
}

/// The userinfo half of `Rv`: `user:pass@host` in one authority.
fn authority_carries_credentials(rest: &str) -> bool {
    let head = rest.split_whitespace().next().unwrap_or("");
    let Some(at) = head.rfind('@') else {
        return false;
    };
    let userinfo = &head[..at];
    let host = &head[at + 1..];
    if host_port_with_secret(userinfo, host) {
        return false;
    }
    userinfo.contains(':') || (!userinfo.contains(['/', '?', '#']) && token_shaped(userinfo))
}

/// `Rv`: does the value carry a credential, a private key, a webhook or a
/// bare `user:pass@` pair?
pub(crate) fn sensitive_value(value: &str) -> bool {
    let text = cap_value(value);
    let mut at = text.find("://");
    while let Some(index) = at {
        let before = text[..index].chars().next_back();
        let scheme_letter =
            before.is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'));
        if scheme_letter
            && index + 3 <= text.len()
            && authority_carries_credentials(&text[index + 3..])
        {
            return true;
        }
        at = text[index + 3..].find("://").map(|next| index + 3 + next);
    }
    if let Some(rest) = text.strip_prefix("//")
        && authority_carries_credentials(rest)
    {
        return true;
    }
    let bare = BARE_USERINFO.is_match(text);
    if bare && !is_windows_path(text) {
        let space = text.find(char::is_whitespace).unwrap_or(text.len());
        let Some(at) = text[..space].rfind('@') else {
            return ASSIGNED_SECRET.is_match(text)
                || WEBHOOK.is_match(text)
                || SONAR_LOGIN.is_match(text)
                || PRIVATE_KEY.is_match(text)
                || AUTHORIZATION.is_match(text)
                || TOKEN_PAIR.is_match(text)
                || BEARER.is_match(text);
        };
        let userinfo = &text[..at];
        let host = &text[at + 1..];
        if !PURL.is_match(text) && !host_port_with_secret(userinfo, host) {
            return true;
        }
    }
    ASSIGNED_SECRET.is_match(text)
        || WEBHOOK.is_match(text)
        || SONAR_LOGIN.is_match(text)
        || PRIVATE_KEY.is_match(text)
        || AUTHORIZATION.is_match(text)
        || TOKEN_PAIR.is_match(text)
        || BEARER.is_match(text)
}

/// `/^[a-z]:[\\/]/i`: a Windows drive path, not a credential pair.
fn is_windows_path(value: &str) -> bool {
    let bytes: Vec<char> = value.chars().take(3).collect();
    bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == ':'
        && matches!(bytes[2], '\\' | '/')
}

// The secret-name chain (`bNn`, `mn`, `tt`, `$J`, `vEr`, `Sn`).

static BENIGN_SUFFIX: Matcher = Matcher::new(
    r"^(?:USER(?:NAME)?|ID|IDS|STORE|FILE|FILES|PATH|PATHS|DIR|DIRECTORY|LOCATION|URL|URI|HOST|PORT|ALIAS|TYPE|PREFERENCE|SCHEMES?|ENABLED?|DISABLED?|MODE|CLASS|PROVIDER|ALGORITHM|FORMAT|LENGTH|SIZE|BITS|TIMEOUT|TTL|HEADER|NAME|NAMES|PREFIX|SUFFIX|VERSION|ENCODING|POLICY|COUNT|CACHE|SERVICE|ENDPOINT|REGION|SCOPE|SCOPES|AUDIENCE|ISSUER|EXPIRY|EXPIRATION|ROTATION|REQUIRED|OPTIONAL|SECONDS?|SECS?|MS|MILLIS(?:ECONDS)?|MINUTES?|MINS?|HOURS?|DAYS?|AGE|CAPACITY|RATE|INTERVAL|DELAY|PERIOD|DURATION|VALIDITY|LIFETIME|WINDOW|MAX|MIN|LIMIT|THRESHOLD|BUDGET|RETRY|RETRIES|ATTEMPTS)$",
);
static SECRET_ID_SUFFIX: Matcher = Matcher::new(r"(?:PASSWORD|PASSWD|SECRET)S?[._-]ID$");
/// The reference's short benign-tail list (`mn`), distinct from the long
/// `Li` list `tt` uses.
static BENIGN_TAIL: Matcher =
    Matcher::new(r"(?:user(?:name)?|id|store|file|path|dir|location|url|host|port|alias|type)$");
/// `Xt`'s version-shaped host tail: `v?<digit>` or `sha<digits>:...`.
static VERSIONISH: Matcher = Matcher::new(r"(?i)^(?:v?[0-9]|sha[0-9]*:)");
static SONAR_KEY: Matcher =
    Matcher::new(r"^(?:projectKey|moduleKey|componentKey|ruleKey|resourceKey)$");
static CONNECTION_STRING: Matcher = Matcher::new(r"CONN(ECT(ION)?)?_?STR(ING)?S?(?=$|[_0-9])");
static AUTH0: Matcher = Matcher::new(r"^AUTH0_");
static GIT_CONFIG_KEY: Matcher = Matcher::new(r"^GIT_CONFIG_KEY_[0-9][A-Za-z0-9_]*$");
static SECRET_WORD: Matcher =
    Matcher::new(r"^(?:PASSWORDS?|PASSWD|PASSPHRASE|SECRETS?|TOKENS?|KEYS?|APIKEY|CREDENTIALS?)$");
static NUMERICISH: Matcher = Matcher::new(r"^(?:[0-9]+[a-z]{0,2}|true|false)$");
static PATH_VALUE: Matcher = Matcher::new(r"^(?:[\\/~]|[a-z]:[\\/]|file:)");
static USERNAME: Matcher = Matcher::new(r"^IDS?$");
static PASSWORD_WORD: Matcher = Matcher::new(r"^(?:PASSWORDS?|PASSWD|SECRETS?)$");

/// `Vt`: the connection/auth name pattern built from the reference's name
/// lists.
static SECRET_NAME: Matcher = Matcher::new(
    r"(?i)((^|_)(TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|KEY|AUTH|COOKIE|PAT|DSN|WEBHOOK|CREDENTIAL|CREDENTIALS|CREDS|APIKEY|ACCESSKEY|SECRETKEY|ACCOUNTKEY|PRIVATEKEY|AUTHKEY|SSHKEY|SIGNINGKEY|MASTERKEY|DEPLOYKEY|ENCRYPTIONKEY|PGPASSWORD|SSHPASS|(KEY|SECRET|PASSWORD|CREDENTIAL)S)|_(PWD|PASS|JWT)|(TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE))(?=$|[_0-9])",
);
static BUNDLE_NAME: Matcher = Matcher::new(
    r"(?i)^(?:INPUT_)?BUNDLE_(?!(?:BUILD|LOCAL|MIRROR|PATH|WITH|WITHOUT|CACHE|DISABLE|IGNORE|ONLY)__(?!(?:[A-Za-z0-9]+(?:___[A-Za-z0-9]+)*__)+[A-Za-z]{2,}$))[A-Za-z0-9_]*__",
);

/// `Ie`: camel case to snake case.
fn camel_to_snake(value: &str) -> String {
    static LOWER_UPPER: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    static UPPER_RUN: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    let lower_upper =
        LOWER_UPPER.get_or_init(|| fancy_regex::Regex::new(r"([a-z0-9])([A-Z])").ok());
    let upper_run = UPPER_RUN.get_or_init(|| fancy_regex::Regex::new(r"([A-Z])([A-Z][a-z])").ok());
    let first = lower_upper
        .as_ref()
        .map_or_else(|| value.to_owned(), |regex| regex.replace_all(value, "$1_$2").into_owned());
    upper_run
        .as_ref()
        .map_or_else(|| first.clone(), |regex| regex.replace_all(&first, "$1_$2").into_owned())
}

/// `on`: the OAuth/NextAuth spellings folded before the camel split.
fn oauth_folded(value: &str) -> String {
    let folded = value.replace("OAuth", "Oauth").replace("NextAuth", "Nextauth");
    camel_to_snake(&folded)
}

/// `qe`/`yEr`: a connection-string name in either spelling.
fn connection_string(value: &str) -> bool {
    CONNECTION_STRING.is_match(value) || CONNECTION_STRING.is_match(&oauth_folded(value))
}

/// `$J`: a secret-looking name by the reference's token, Auth0, bundle and
/// connection-string heuristics.
fn secret_shaped(name: &str) -> bool {
    let stripped = AUTH0
        .compiled()
        .map_or_else(|| name.to_owned(), |regex| regex.replace(name, "").into_owned())
        .replace('-', "_");
    let matched = SECRET_NAME.is_match(&stripped)
        || SECRET_NAME.is_match(&oauth_folded(&stripped))
        || connection_string(&stripped)
        || BUNDLE_NAME.is_match(&stripped);
    matched && !GIT_CONFIG_KEY.is_match(name)
}

/// `bNn`: the last-segment secret-name detector.
fn secret_name(name: &str) -> bool {
    const SONAR_NAMES: [&str; 3] = ["sonar.login", "sonar.token", "sonar.password"];
    const SONAR_EXEMPT: [&str; 1] = ["sonar.pullrequest.key"];
    let lowered = name.to_lowercase();
    if SONAR_NAMES.contains(&lowered.as_str()) {
        return true;
    }
    let last = name.rsplit('.').next().unwrap_or("");
    let tokens: Vec<String> = camel_to_snake(last)
        .split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let upper = part.to_uppercase();
            let trimmed = upper.trim_end_matches(|ch: char| ch.is_ascii_digit());
            trimmed.to_owned()
        })
        .filter(|part| !part.is_empty())
        .collect();
    let Some(last_token) = tokens.last() else {
        return false;
    };
    if name.to_lowercase().starts_with("sonar.") {
        if last_token == "SECURED" {
            return true;
        }
        let exempt = SONAR_KEY.is_match(last) || SONAR_EXEMPT.contains(&lowered.as_str());
        if exempt && !repeated_secret(name) {
            return false;
        }
    }
    if secret_shaped(&last.replace('-', "_"))
        || repeated_secret(name)
        || CONNECTION_STRING.is_match(&camel_to_snake(name).replace(['.', '-'], "_"))
    {
        return true;
    }
    last_token == "USERNAME" || (last_token == "USER" && tokens.len() > 1)
}

/// `tt`: a secret word earlier in the dotted/underscored name.
fn repeated_secret(name: &str) -> bool {
    let parts: Vec<String> = camel_to_snake(name)
        .to_uppercase()
        .split(['.', '_', '-'])
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    let Some(last) = parts.last() else {
        return false;
    };
    let previous = if parts.len() >= 2 { parts[parts.len() - 2].as_str() } else { "" };
    let earlier =
        parts[..parts.len().saturating_sub(1)].iter().any(|part| SECRET_WORD.is_match(part));
    earlier
        && (!BENIGN_SUFFIX.is_match(last)
            || (USERNAME.is_match(last) && PASSWORD_WORD.is_match(previous)))
}

/// `vEr`: a boolean or numeric value on a name that is not itself a secret.
fn numeric_value(name: &str, value: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or("");
    NUMERICISH.is_match(value) && !secret_shaped(&last.replace('-', "_")) && !repeated_secret(name)
}

/// `mn`: a secret name whose value is not a plain marker.
fn named_secret(name: &str, value: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or("");
    secret_name(name)
        && (SECRET_ID_SUFFIX.is_match(&camel_to_snake(name)) || !BENIGN_TAIL.is_match(last))
        && !numeric_value(name, value)
}

/// `Sn`: `mn` for a value that is not a path.
fn secret_value(name: &str, value: &str) -> bool {
    named_secret(name, value) && !PATH_VALUE.is_match(value)
}

// The define-token chain (`me`, `dn`, `Oi`, `Ai`, `zt`, `Ei`, `Ken`).

static JAVA_FLAG: Matcher = Matcher::new(
    r"(?s)^-(?:X(?:mx|ms|ss|mn|rs|int|comp|mixed|batch|diag|debug|future|prof|noclassgc|internalversion|check:jni|share:(?:on|off|auto|dump)|verify(?::[a-z]+)?|log(?::.*)?|loggc:.+|bootclasspath(?:/[ap])?:.+|runjdwp:.+|dock:.+|startOnFirstThread|showSettings(?::[a-z]+)?)[0-9kKmMgGtT]*$|XX:[+-]?[A-Za-z][A-Za-z0-9_]*(?:=.*)?$|(?:javaagent|agentlib|agentpath):.|verbose(?::[a-z]+)?$|[ed](?:s?a)(?::[a-z][A-Za-z0-9_$]*(?:\.[A-Za-z0-9_$]+)*(?:\.\.\.)?)?$|(?:server|client|d64|showversion)$|-(?:add-opens|add-exports|add-reads|add-modules|limit-modules|patch-module|module-path|upgrade-module-path|class-path|enable-native-access|illegal-access|enable-preview|source|release)(?:=.*)?$|(?:cp|classpath|p)$)",
);
static DEFINE_LONG: Matcher = Matcher::new(r"(?s)^-D[A-Za-z_][A-Za-z0-9_.-]*=.+$");
static DEFINE_SETTER: Matcher = Matcher::new(r"^-D[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z0-9_]+)+=$");
static DEFINE_BARE: Matcher = Matcher::new(r"^-D[A-Za-z_][A-Za-z_.]*$");
static LONG_FLAG: Matcher = Matcher::new(r"(?s)^--[a-z][a-z0-9-]*(?:=.*)?$");
static AT_OR_SHORT: Matcher = Matcher::new(r"^(?:@|-[A-Za-z]{1,4}[0-9]{0,2}$)");
static RESIDUAL: Matcher = Matcher::new(
    r"(?i)^-D(?:(?:(?:https?|ftp)\.proxy(?:User|Password)|socksProxy(?:User|Password)|java\.net\.socks\.(?:username|password))=\S*$|[\w.-]*trust-?store-?password=changeit$)",
);
static CREDENTIAL_TAIL: Matcher = Matcher::new(
    r#"(?i)(?:\b(?:Bearer|Basic|token)|authorization\s*[:=]\s*["']?(?:[a-z][a-z0-9_-]*)?|-token\s*[:=])\s*["']?$"#,
);
static PASSWORD_FILE: Matcher =
    Matcher::new(r"^(?:-emp|--encrypt-master-password|-ep|--encrypt-password)$");
static SETTINGS_FLAG: Matcher = Matcher::new(
    r"^(?:--?settings|--?global-settings|--?install-settings|--?project-settings|-gs|-is|-ps|-s)(?:=(.+))?$",
);
static SETTINGS_SHORT: Matcher = Matcher::new(r"^-g?s=?(.+)$");
static IVY_FLAG: Matcher = Matcher::new(r"^-{1,2}(?:ivy|sbt-dir|sbt-boot)(?:=(.+))?$");
static VALUE_OPTION: Matcher = Matcher::new(
    r"^(?:-D|--define|-f|--file|-pl|--projects|-rf|--resume-from|-l|--log-file|-t|--toolchains|-gt|--global-toolchains|-itr|--install-toolchains|-P|--activate-profiles|-b|--builder|-T|--threads|-emp|--encrypt-master-password|-ep|--encrypt-password)$",
);
static JAVA_SPECIFIC: Matcher = Matcher::new(
    r"^(?:javax\.net\.ssl\.trustStore|java\.io\.tmpdir|java\.security\.egd|java\.library\.path|jna\.library\.path|java\.class\.path|(?:https?|ftp)\.nonProxyHosts|socksNonProxyHosts|jna\.tmpdir|java\.util\.logging\.config\.file|log4j2?\.configurationFile|logback\.configurationFile|logging\.config|user\.dir|file\.encoding|maven\.multiModuleProjectDirectory|library\.jansi\.path|jansi\.tmpdir)$",
);
static JAVA_OPTION: Matcher = Matcher::new(
    r"^-(?:X|XX:|javaagent:|agentlib:|agentpath:|verbose|ea\b|da\b|esa$|dsa$|server$|client$|d64$|showversion$|-(?:add-opens|add-exports|add-reads|add-modules|limit-modules|patch-module|module-path|upgrade-module-path|class-path|enable-native-access|illegal-access|enable-preview|source|release)\b|(?:cp|classpath|p)$)",
);
static BARE_OPTION_VALUE: Matcher = Matcher::new(
    r"^-(?:--(?:add-opens|add-exports|add-reads|add-modules|limit-modules|patch-module|module-path|upgrade-module-path|class-path|enable-native-access|source|release)|cp|classpath|p)$",
);
static TOUCHES_PATH: Matcher = Matcher::new(r"[\\/]|^[@~]");
static SAFE_TOKEN: Matcher = Matcher::new(r"^[A-Za-z0-9_.,:=/@+~*?-]+$");
static SAFE_TOKEN_WITH_PIPE: Matcher = Matcher::new(r"^[A-Za-z0-9_.,:=/@+~|*?-]+$");
static PRIVATE_SETTING: Matcher = Matcher::new(
    r"^(?:maven\.(?:user\.settings|global\.settings|installation\.settings|project\.settings|settings\.security|repo\.local|home)|settings\.security|gradle\.user\.home|sbt\.(?:boot\.credentials|repository\.config|global\.base|ivy\.home|boot\.directory)|user\.home)$",
);
static SONAR_KEYSTORE_EXEMPT: Matcher = Matcher::new(r"(?i)key.?store|cert|pkcs|p12|pfx|\.pem$");

/// `me`: a token that is a JVM/launcher flag rather than a contribution.
fn launcher_flag(value: &str) -> bool {
    if DEFINE_LONG.is_match(value)
        || DEFINE_SETTER.is_match(value)
        || DEFINE_BARE.is_match(value)
        || LONG_FLAG.is_match(value)
        || JAVA_FLAG.is_match(value)
        || AT_OR_SHORT.is_match(value)
    {
        return true;
    }
    if let Some(rest) = value.strip_prefix("-J-")
        && launcher_flag(rest)
    {
        return true;
    }
    false
}

/// `dn`: a `-Dname=<inner args>` word's inner tokens, residuals removed.
fn define_inner(word: &str) -> Option<Vec<String>> {
    static INNER: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    let inner = INNER.get_or_init(|| fancy_regex::Regex::new(r"(?s)^-D[^=]+=\s*(-.*)$").ok());
    let captures = inner.as_ref()?.captures(word).ok().flatten()?;
    let text = captures.get(1)?.as_str();
    let tokens = tokenize(text)?;
    Some(
        tokens
            .into_iter()
            .map(|token| strip_java_prefix(&token))
            .filter(|token| !RESIDUAL.is_match(token))
            .collect(),
    )
}

/// `Oi`: a `-Dname=` whose inner token list cannot be parsed.
fn unparseable_define(word: &str) -> bool {
    static INNER: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    let inner = INNER.get_or_init(|| fancy_regex::Regex::new(r"(?s)^-D[^=]+=\s*(-.*)$").ok());
    inner.as_ref().is_some_and(|regex| {
        regex.captures(word).ok().flatten().is_some_and(|captures| {
            captures.get(1).is_some_and(|text| tokenize(text.as_str()).is_none())
        })
    })
}

/// `zt`: one token's credential verdict.
fn token_carries_secret(token: &str, previous: Option<&str>, scrub: bool) -> bool {
    static DEFINE_VALUE: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    if PASSWORD_FILE.is_match(token) {
        return true;
    }
    let define = DEFINE_VALUE.get_or_init(|| fancy_regex::Regex::new(r"(?s)^-D([^=]+)=(.+)$").ok());
    if let Some(captures) = define.as_ref().and_then(|regex| regex.captures(token).ok().flatten()) {
        let name = captures.get(1).map_or("", |found| found.as_str());
        let value = captures.get(2).map_or("", |found| found.as_str());
        if secret_value(name, value) || sensitive_value(value) {
            return true;
        }
        if scrub {
            let sonar_exempt = name.to_lowercase().starts_with("sonar.")
                && !secret_name(name)
                && !SONAR_KEYSTORE_EXEMPT.is_match(name);
            return PRIVATE_SETTING.is_match(name)
                || token.contains('\\')
                || (!JAVA_SPECIFIC.is_match(name) && !sonar_exempt && touches_path(value));
        }
        return false;
    }
    if sensitive_value(token) {
        return true;
    }
    if scrub {
        let previous_is_bare_option = previous.is_some_and(|prev| BARE_OPTION_VALUE.is_match(prev));
        return !JAVA_OPTION.is_match(token) && !previous_is_bare_option && touches_path(token);
    }
    false
}

/// `Yt`: a value that touches the filesystem.
fn touches_path(value: &str) -> bool {
    TOUCHES_PATH.is_match(value)
}

/// `wEr`: the settings flags that take a value.
#[allow(
    clippy::option_option,
    reason = "the outer None is 'not a settings flag' and the inner None is 'the flag takes the next token'"
)]
fn settings_flag_value(token: &str) -> Option<Option<String>> {
    if let Some(captures) =
        SETTINGS_FLAG.compiled().and_then(|regex| regex.captures(token).ok().flatten())
    {
        return Some(captures.get(1).map(|found| found.as_str().to_owned()));
    }
    SETTINGS_SHORT
        .compiled()
        .and_then(|regex| regex.captures(token).ok().flatten())
        .map(|captures| captures.get(1).map(|found| found.as_str().to_owned()))
}

/// `EEr`: the ivy/sbt directory flags that take a value.
#[allow(
    clippy::option_option,
    reason = "the outer None is 'not an ivy flag' and the inner None is 'the flag takes the next token'"
)]
fn ivy_flag_value(token: &str) -> Option<Option<String>> {
    IVY_FLAG
        .compiled()
        .and_then(|regex| regex.captures(token).ok().flatten())
        .map(|captures| captures.get(1).map(|found| found.as_str().to_owned()))
}

/// `Ei`: an option whose next token is its value. `wEr`/`EEr` count only
/// when the flag carries no inline value (`=== ""`).
fn takes_value(token: &str) -> bool {
    match settings_flag_value(token) {
        Some(None) => return true,
        Some(Some(_)) => return false,
        None => {}
    }
    match ivy_flag_value(token) {
        Some(None) => return true,
        Some(Some(_)) => return false,
        None => {}
    }
    VALUE_OPTION.is_match(token) || BARE_OPTION_VALUE.is_match(token)
}

/// `Ai`: whether one word carries a secret, including a nested define.
fn word_carries_secret(word: &str, previous: Option<&str>, scrub: bool) -> bool {
    static DEFINE_NAME: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    let Some(inner) = define_inner(word) else {
        return token_carries_secret(word, previous, scrub);
    };
    let name = DEFINE_NAME.get_or_init(|| fancy_regex::Regex::new(r"^-D([^=]+)=").ok());
    let name_text = name
        .as_ref()
        .and_then(|regex| regex.captures(word).ok().flatten())
        .and_then(|captures| captures.get(1).map(|found| found.as_str().to_owned()))
        .unwrap_or_default();
    let value = word.get(name_text.len() + 3..).unwrap_or("");
    if unparseable_define(word) || secret_value(&name_text, value) || joined_carries_secret(&inner)
    {
        return true;
    }
    inner.iter().enumerate().any(|(index, token)| {
        let prev = if index > 0 { Some(inner[index - 1].as_str()) } else { None };
        token_carries_secret(token, prev, scrub)
            || (index + 1 < inner.len()
                && !launcher_flag(&inner[index + 1])
                && CREDENTIAL_TAIL.is_match(token)
                && sensitive_value(&format!("{token} {}", inner[index + 1])))
    })
}

/// `Ken`: the joined contributions still carry a credential.
fn joined_carries_secret(tokens: &[String]) -> bool {
    let joined: Vec<String> = tokens
        .iter()
        .map(|token| {
            if launcher_flag(token) {
                let value = token.split_once('=').map_or("", |(_, rest)| rest);
                format!("; {value}")
            } else {
                token.clone()
            }
        })
        .collect();
    sensitive_value(&joined.join(" "))
}

/// `jt`: a word's contribution list.
fn contributions(word: &str) -> Vec<String> {
    define_inner(word).unwrap_or_else(|| vec![word.to_owned()])
}

/// `ZHe`: strip a leading `-J` from a nested flag.
fn strip_java_prefix(token: &str) -> String {
    token.strip_prefix("-J").filter(|rest| rest.starts_with('-')).unwrap_or(token).to_owned()
}

/// `_n`: `--define=` names the same setting as `-D`.
fn normalize_define(token: &str) -> String {
    token.strip_prefix("--define=").map_or_else(|| token.to_owned(), |rest| format!("-D{rest}"))
}

/// `lze`: the reference's whitespace tokenizer. Quotes group a token and are
/// kept in the raw text; an unterminated quote is no token list at all.
fn tokenize(value: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = value.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if matches!(ch, ' ' | '\t' | '\n' | '\r') {
            if started {
                tokens.push(std::mem::take(&mut current));
                started = false;
            }
            index += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            let mut end = None;
            for (offset, candidate) in chars[index + 1..].iter().enumerate() {
                if *candidate == ch {
                    end = Some(index + 1 + offset);
                    break;
                }
            }
            let end = end?;
            current.extend(&chars[index + 1..end]);
            started = true;
            index = end + 1;
            continue;
        }
        current.push(ch);
        started = true;
        index += 1;
    }
    if started {
        tokens.push(current);
    }
    Some(tokens)
}

/// `Yen`: the scanner's name spelling.
fn scanner_name(name: &str) -> String {
    name.to_uppercase().replace('-', "_")
}

/// The Java/Maven tool variables `tPt` tokenizes (`gn`/`SEr`).
const JAVA_ENV_NAMES: [&str; 18] = [
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "_JAVA_OPTIONS",
    "IBM_JAVA_OPTIONS",
    "OPENJ9_JAVA_OPTIONS",
    "MAVEN_OPTS",
    "GRADLE_OPTS",
    "MAVEN_ARGS",
    "MAVEN_CONFIG",
    "ANT_OPTS",
    "ANT_ARGS",
    "JAVA_OPTS",
    "SBT_OPTS",
    "JVM_OPTS",
    "LEIN_JVM_OPTS",
    "ES_JAVA_OPTS",
    "SONAR_SCANNER_OPTS",
    "SONAR_SCANNER_JAVA_OPTS",
];

/// `Ni`: the JVM variables whose safe charset admits a pipe.
const PIPE_ENV_NAMES: [&str; 5] = [
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "_JAVA_OPTIONS",
    "IBM_JAVA_OPTIONS",
    "OPENJ9_JAVA_OPTIONS",
];

/// `tPt`: the Java/Maven tool-variable scanner. `None` when the name is not
/// one of the tool variables (the caller falls back to `Rv`), `Some` with the
/// value to keep otherwise.
pub(crate) fn value_scanner(name: &str, value: &str) -> Option<String> {
    let normalized = scanner_name(name);
    let bare = normalized.strip_prefix("INPUT_").unwrap_or(&normalized);
    if bare == "GOFLAGS" {
        return Some(if over_value_cap(value) { String::new() } else { goflags(value) });
    }
    if !JAVA_ENV_NAMES.contains(&bare) {
        return None;
    }
    let too_long = over_value_cap(value);
    // An over-cap value and an unterminated quote both blank the variable
    // (`r === null` -> "").
    let Some(tokens) = (if too_long { None } else { tokenize(value) }) else {
        return Some(String::new());
    };
    let mut words: Vec<Token> = tokens
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            let previous = if index > 0 { Some(tokens[index - 1].as_str()) } else { None };
            let unprefixed = strip_java_prefix(raw);
            let word = if previous.is_some_and(|prev| Matcher::is_match(&DEFINE_KEYWORD, prev)) {
                format!("-D{raw}")
            } else {
                normalize_define(&unprefixed)
            };
            Token { raw: raw.clone(), residual: RESIDUAL.is_match(&word), word, goes: false }
        })
        .collect();
    let scrub = true;
    // Pass 1: per-token verdicts.
    for index in 0..words.len() {
        if words[index].residual {
            continue;
        }
        let previous = if index > 0 { Some(words[index - 1].word.clone()) } else { None };
        let next = words.get(index + 1).cloned();
        let mut goes = word_carries_secret(&words[index].word, previous.as_deref(), scrub);
        if let Some(next) = &next
            && !next.residual
            && !launcher_flag(&next.word)
            && CREDENTIAL_TAIL.is_match(&words[index].word)
            && sensitive_value(&format!("{} {}", words[index].word, next.word))
        {
            goes = true;
        }
        words[index].goes = goes;
        if goes
            && let Some(next) = &next
            && !launcher_flag(&next.word)
            && CREDENTIAL_TAIL.is_match(&words[index].word)
        {
            words[index + 1].goes = true;
        }
    }
    // Pass 2: neighbour flags.
    for index in 1..words.len() {
        if PASSWORD_FILE.is_match(&words[index - 1].word) {
            words[index].goes = true;
        }
        let previous_is_value_option = takes_value(&words[index - 1].word);
        let current_goes = words[index].goes;
        let current_bare = !strip_java_prefix(&words[index].raw).starts_with('-');
        if current_goes && current_bare && previous_is_value_option {
            words[index - 1].goes = true;
        }
    }
    // Pass 3: drop multi-token defines that still carry a credential.
    let mut kept: Vec<Token> = words.iter().filter(|token| !token.goes).cloned().collect();
    'outer: while joined_carries_secret(
        &kept.iter().filter(|token| !token.residual).flat_map(contributions_of).collect::<Vec<_>>(),
    ) {
        let live: Vec<Token> = kept.iter().filter(|token| !token.residual).cloned().collect();
        for size in 2..=4 {
            for start in 0..live.len().saturating_sub(size - 1) {
                let window = &live[start..start + size];
                let contributions: Vec<String> = window.iter().flat_map(contributions_of).collect();
                if joined_carries_secret(&contributions) {
                    for token in window {
                        let raw = token.raw.clone();
                        for entry in &mut kept {
                            if entry.raw == raw {
                                entry.goes = true;
                            }
                        }
                    }
                    kept.retain(|token| !token.goes);
                    continue 'outer;
                }
            }
        }
        for entry in &mut kept {
            entry.goes = true;
        }
        kept.clear();
    }
    if kept.len() == words.len() {
        return Some(value.to_owned());
    }
    let charset = if PIPE_ENV_NAMES.contains(&bare) { &SAFE_TOKEN_WITH_PIPE } else { &SAFE_TOKEN };
    if kept.iter().all(|token| charset.is_match(&token.raw)) {
        Some(kept.iter().map(|token| token.raw.as_str()).collect::<Vec<_>>().join(" "))
    } else {
        Some(String::new())
    }
}

/// `D`: the literal `-D`/`--define` keyword before a separate value token.
static DEFINE_KEYWORD: Matcher = Matcher::new(r"^(?:-D|--define)$");

/// `contributions_of`: `jt`.
fn contributions_of(token: &Token) -> Vec<String> {
    contributions(&token.word)
}

#[derive(Clone)]
struct Token {
    raw: String,
    word: String,
    residual: bool,
    goes: bool,
}

/// `Xi`: the GOFLAGS scanner. Returns the original text when nothing carries
/// a secret, the surviving tokens when something does, and an empty string
/// when nothing survives.
fn goflags(value: &str) -> String {
    let raw_tokens: Vec<String> =
        value.split_whitespace().filter(|token| !token.is_empty()).map(str::to_owned).collect();
    let mut carried_define = false;
    let mut entries: Vec<GoToken> = Vec::with_capacity(raw_tokens.len());
    for raw in &raw_tokens {
        let bare = raw.replace(['"', '\''], "");
        let contribution = strip_flag_prefix(&bare);
        let x_match = goflags_x_value(&bare, carried_define);
        let before_x = x_match.as_ref().map(|found| bare[..found.0].to_owned()).unwrap_or_default();
        carried_define = is_bare_x(&bare);
        let Some((key, value)) = x_match.map(|found| found.1) else {
            let goes = (has_x_word(&bare) && !is_bare_x(&bare)) || sensitive_value(&contribution);
            entries.push(GoToken { bare, contribution, goes });
            continue;
        };
        let last = key.rsplit('/').next().unwrap_or("");
        let goes = named_secret(last, &value)
            || sensitive_value(&value)
            || sensitive_value(&key)
            || (!before_x.is_empty() && sensitive_value(&before_x));
        entries.push(GoToken { bare, contribution, goes });
    }
    // Adjacent runs whose joined contributions still carry a credential.
    for start in 0..entries.len() {
        for size in 2..=4 {
            if start + size > entries.len() {
                break;
            }
            let window = &entries[start..start + size];
            if window.iter().any(|entry| entry.goes)
                || window[1..].iter().any(|entry| entry.bare.starts_with('-'))
            {
                break;
            }
            let joined: Vec<String> =
                window.iter().map(|entry| entry.contribution.clone()).collect();
            if sensitive_value(&joined.join(" ")) {
                for entry in &mut entries[start..start + size] {
                    entry.goes = true;
                }
                break;
            }
        }
    }
    // A bare `-X` takes the next token with it.
    for index in 0..entries.len() {
        if !is_bare_x(&entries[index].bare) {
            continue;
        }
        let next_goes = entries.get(index + 1).is_none_or(|next| next.goes);
        let goes = next_goes || entries[index].goes;
        entries[index].goes = goes;
        if let Some(next) = entries.get_mut(index + 1) {
            next.goes = goes;
        }
    }
    // Quote groups: a quoted run is one unit.
    let mut groups: Vec<Option<usize>> = vec![None; raw_tokens.len()];
    let mut open: Option<(usize, char)> = None;
    for (index, raw) in raw_tokens.iter().enumerate() {
        let Some(first) = raw.chars().next() else {
            continue;
        };
        if open.is_none() {
            if matches!(first, '"' | '\'') && !(raw.len() > 1 && raw.ends_with(first)) {
                open = Some((index, first));
                groups[index] = Some(index);
            }
            continue;
        }
        let Some((group, quote)) = open else {
            continue;
        };
        groups[index] = Some(group);
        if raw.ends_with(quote) {
            open = None;
        }
    }
    if let Some((group, _)) = open {
        for (index, entry) in entries.iter_mut().enumerate() {
            if groups[index] == Some(group) {
                entry.goes = true;
            }
        }
    }
    for index in 0..entries.len() {
        if groups[index].is_some() && entries[index].goes {
            let group = groups[index];
            for (other, entry) in entries.iter_mut().enumerate() {
                if groups[other] == group {
                    entry.goes = true;
                }
            }
        }
    }
    if entries.iter().all(|entry| !entry.goes) {
        return value.to_owned();
    }
    raw_tokens
        .iter()
        .enumerate()
        .filter(|(index, raw)| {
            !entries[*index].goes && (groups[*index].is_some() || SAFE_TOKEN.is_match(raw))
        })
        .map(|(_, raw)| raw.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

struct GoToken {
    bare: String,
    contribution: String,
    goes: bool,
}

/// `I`: the `-X name=value` match position and its key/value.
fn goflags_x_value(value: &str, carried_define: bool) -> Option<(usize, (String, String))> {
    static X_VALUE: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    static FOLLOW_VALUE: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    let x_value = X_VALUE
        .get_or_init(|| fancy_regex::Regex::new(r"(?:^|[=\s])--?X[= ]?([^\s=]+)=(.*)$").ok());
    if let Some(captures) = x_value.as_ref().and_then(|regex| regex.captures(value).ok().flatten())
    {
        let key = captures.get(1).map_or_else(String::new, |found| found.as_str().to_owned());
        let inline_value =
            captures.get(2).map_or_else(String::new, |found| found.as_str().to_owned());
        let start = captures.get(0).map_or(0, |found| found.start());
        return Some((start, (key, inline_value)));
    }
    if !carried_define {
        return None;
    }
    let follow =
        FOLLOW_VALUE.get_or_init(|| fancy_regex::Regex::new(r"^()([^\s=-][^\s=]*)=(.*)$").ok());
    let captures = follow.as_ref()?.captures(value).ok().flatten()?;
    let key = captures.get(2).map(|found| found.as_str().to_owned())?;
    let inline_value = captures.get(3).map_or_else(String::new, |found| found.as_str().to_owned());
    Some((0, (key, inline_value)))
}

/// `--foo=` prefix removal for the contribution text.
fn strip_flag_prefix(value: &str) -> String {
    static FLAG_PREFIX: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    let regex = FLAG_PREFIX.get_or_init(|| fancy_regex::Regex::new(r"^--?[\w-]+=").ok());
    regex.as_ref().map_or_else(|| value.to_owned(), |regex| regex.replace(value, "").into_owned())
}

/// `/(?:^|[=\s])--?X\b/`
fn has_x_word(value: &str) -> bool {
    static X_WORD: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    X_WORD
        .get_or_init(|| fancy_regex::Regex::new(r"(?:^|[=\s])--?X\b").ok())
        .as_ref()
        .is_some_and(|regex| regex.is_match(value).unwrap_or(false))
}

/// `/(?:^|=)--?X$/`
fn is_bare_x(value: &str) -> bool {
    static BARE_X: OnceLock<Option<fancy_regex::Regex>> = OnceLock::new();
    BARE_X
        .get_or_init(|| fancy_regex::Regex::new(r"(?:^|=)--?X$").ok())
        .as_ref()
        .is_some_and(|regex| regex.is_match(value).unwrap_or(false))
}

/// `_Er`: does the value need blanking? `tPt` decides for its names and
/// `Rv` covers the rest.
pub(crate) fn blanks_value(name: &str, value: &str) -> bool {
    match value_scanner(name, value) {
        Some(scanned) => scanned != value,
        None => sensitive_value(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The measured tPt cells (2026-11-25): the reference's surviving value
    /// or blank.
    #[test]
    fn the_define_scanner_matches_the_measured_cells() {
        let cases = [
            ("MAVEN_OPTS", "-Xmx1g -Dmaven.repo.local=/secret/repo", "-Xmx1g"),
            ("MAVEN_OPTS", "-Dsonar.login=abc123def", ""),
            (
                "MAVEN_OPTS",
                "-Dhttp.proxyUser=alice -Dhttp.proxyPassword=hunter2",
                "-Dhttp.proxyUser=alice -Dhttp.proxyPassword=hunter2",
            ),
            ("JAVA_TOOL_OPTIONS", "-Xmx1g -Dfile.encoding=UTF-8", "-Xmx1g -Dfile.encoding=UTF-8"),
            (
                "JAVA_TOOL_OPTIONS",
                "-Djavax.net.ssl.trustStore=/etc/trust.jks -Xmx1g",
                "-Djavax.net.ssl.trustStore=/etc/trust.jks -Xmx1g",
            ),
            ("JAVA_TOOL_OPTIONS", "-Ddb.password=supersecret", ""),
        ];
        for (name, value, expected) in cases {
            assert_eq!(value_scanner(name, value).as_deref(), Some(expected), "{name} {value}");
        }
        assert_eq!(value_scanner("PATH", "/usr/bin"), None);
    }

    /// The measured GOFLAGS cells: benign text is untouched, a credential
    /// token takes itself (and a bare `-X`) out, and a plain token survives.
    #[test]
    fn the_goflags_scanner_matches_the_measured_cells() {
        let cases = [
            ("-mod=mod", "-mod=mod"),
            ("a>b", "a>b"),
            ("-mod=mod -X foo=bar", "-mod=mod -X foo=bar"),
            ("-X main.version=1.2.3", "-X main.version=1.2.3"),
            ("-X=flag=value other", "-X=flag=value other"),
            ("-X pkg/password=hunter2", ""),
            ("-X pkg/token=AbCdEfGhIjKlMnOpQrStUvWx123456", ""),
            ("-mod=mod -X pkg/password=hunter2", "-mod=mod"),
        ];
        for (value, expected) in cases {
            assert_eq!(goflags(value), expected, "{value}");
        }
    }

    /// `Rv` recognises the shapes the child-env measurement scrubbed and
    /// leaves the plain controls alone.
    #[test]
    fn the_credential_detector_matches_the_measured_shapes() {
        for secret in [
            "Authorization: Bearer abcdef123456",
            "https://user:pass@example.com/simple",
            "-----BEGIN RSA PRIVATE KEY-----",
            "https://hooks.slack.com/services/T000/B000/abcdefghijklmnop",
            "token: AbCdEfGhIjKlMnOpQrSt",
        ] {
            assert!(sensitive_value(secret), "{secret}");
        }
        for plain in [
            "hello",
            "https://example.com/simple",
            "user",
            "true",
            "1.2.3",
            "npm:package@1.2.3",
            // Measured 2026-11-25: a bare token value is not a credential to
            // `Rv` (the child env keeps ghp_/npm_/sk- values).
            "ghp_abcdefghijklmnopqrstuvwxyz",
            "npm_abcdefghijklmnopqrstuvwxyz",
            "sk-abcdefghijklmnopqrstuvwxyz",
        ] {
            assert!(!sensitive_value(plain), "{plain}");
        }
    }

    /// The broad 20-shape credential set measured through the plugin
    /// expansion on the reference (2026-11-25): each value below is blanked
    /// or kept exactly as the reference did.
    #[test]
    fn the_credential_detector_matches_the_broad_measured_cells() {
        const BLANKED: [&str; 13] = [
            "https://user:pass@host.example/path",
            "user:pass@host.example",
            "Authorization: Basic dXNlcjpwYXNzd29yZA==",
            "sonar.login=abcdef123456",
            "-----BEGIN PRIVATE KEY-----",
            "https://host.example/watch?token=SECRETVALUE123",
            "password=hunter2",
            "https://hooks.slack.com/services/T000/B000/abcdefghijklmnop",
            "prefix http://user:pass@host/x",
            "x-token: AbCdEfGhIjKlMnOpQrSt",
            "postgres://admin:abc@db.example/x",
            "engine=postgres user=admin password=abc123",
            "redis://:secret@cache.example:6379/0",
        ];
        const KEPT: [&str; 7] = [
            "https://host.example/path?clean=yes",
            "jobserver-auth=3,4",
            "host.example:22 user:pass",
            "https://newton.example.com/x",
            "AKIAIOSFODNN7EXAMPLE",
            "https://user@example.com/x",
            "sha256:abcdef0123456789abcdef",
        ];
        for value in BLANKED {
            assert!(sensitive_value(value), "{value}");
        }
        for value in KEPT {
            assert!(!sensitive_value(value), "{value}");
        }
    }

    /// The plugin-path entry point: a Java tool variable uses `tPt`, every
    /// other name falls back to `Rv`.
    #[test]
    fn the_value_entry_point_prefers_the_define_scanner() {
        assert!(blanks_value("MAVEN_OPTS", "-Xmx1g -Dmaven.repo.local=/secret/repo"));
        assert!(blanks_value("JAVA_TOOL_OPTIONS", "-Ddb.password=supersecret"));
        assert!(!blanks_value("JAVA_TOOL_OPTIONS", "-Xmx1g -Dfile.encoding=UTF-8"));
        assert!(blanks_value("SOME_VAR", "Authorization: Bearer abcdef123456"));
        assert!(!blanks_value("SOME_VAR", "hello"));
    }

    /// `Ce` counts UTF-16 code units (`string.length` in the reference), so an
    /// astral character counts as two: 4096 astral chars are 8192 units (at
    /// the cap) and 8193 units (one ASCII char more) is over it.
    #[test]
    fn the_value_cap_counts_utf16_code_units() {
        let at_cap = "\u{1F600}".repeat(4096);
        assert_eq!(at_cap.encode_utf16().count(), 8192);
        assert_eq!(value_scanner("JAVA_TOOL_OPTIONS", &at_cap).as_deref(), Some(at_cap.as_str()));
        assert_eq!(value_scanner("GOFLAGS", &at_cap).as_deref(), Some(at_cap.as_str()));
        let over_cap = format!("{at_cap}a");
        assert_eq!(over_cap.encode_utf16().count(), 8193);
        assert_eq!(value_scanner("JAVA_TOOL_OPTIONS", &over_cap).as_deref(), Some(""));
        assert_eq!(value_scanner("GOFLAGS", &over_cap).as_deref(), Some(""));
        // `Rv` slices to the first 8192 UTF-16 code units before scanning, so
        // a credential past the cap is invisible even when the value holds
        // fewer than 8192 scalar characters.
        let credential_past_cap = format!("{at_cap}password=hunter2");
        assert!(!sensitive_value(&credential_past_cap));
        let credential_within_cap = format!("password=hunter2{at_cap}");
        assert!(sensitive_value(&credential_within_cap));
    }
}
