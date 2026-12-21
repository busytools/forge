//! Shared `ProviderHost` doubles for the pure provider tests: a real
//! local client builder, a host that refuses to build one, a host whose
//! UA probe fails, and a host that refuses every call.

use std::time::Duration;

use async_trait::async_trait;

use crate::ProviderHost;

pub(crate) struct LocalHost;

#[async_trait]
impl ProviderHost for LocalHost {
    fn http_client(&self, timeout: Duration) -> Result<reqwest::Client, String> {
        reqwest::Client::builder().timeout(timeout).build().map_err(|e| e.to_string())
    }

    fn streaming_http_client(
        &self,
        _connect_timeout: Duration,
        _idle_timeout: Duration,
    ) -> Result<reqwest::Client, String> {
        unreachable!("no probe streams a response")
    }

    async fn user_agent(&self) -> Result<String, String> {
        unreachable!("the probes using this host send no User-Agent header")
    }
}

pub(crate) struct UnreachableHost;

#[async_trait]
impl ProviderHost for UnreachableHost {
    fn http_client(&self, _timeout: Duration) -> Result<reqwest::Client, String> {
        unreachable!("the probe must not build a client for this account")
    }

    fn streaming_http_client(
        &self,
        _connect_timeout: Duration,
        _idle_timeout: Duration,
    ) -> Result<reqwest::Client, String> {
        unreachable!("the probe must not build a client for this account")
    }

    async fn user_agent(&self) -> Result<String, String> {
        unreachable!("the probe must not resolve a UA for this account")
    }
}

pub(crate) struct FailingUaHost;

#[async_trait]
impl ProviderHost for FailingUaHost {
    fn http_client(&self, _timeout: Duration) -> Result<reqwest::Client, String> {
        reqwest::Client::builder().build().map_err(|e| e.to_string())
    }

    fn streaming_http_client(
        &self,
        _connect_timeout: Duration,
        _idle_timeout: Duration,
    ) -> Result<reqwest::Client, String> {
        unreachable!("no probe streams a response")
    }

    async fn user_agent(&self) -> Result<String, String> {
        Err("claude missing from PATH".to_owned())
    }
}

pub(crate) struct EmptyHost;

#[async_trait]
impl ProviderHost for EmptyHost {
    fn http_client(&self, _timeout: Duration) -> Result<reqwest::Client, String> {
        unreachable!("the probe must not build a client for a missing credential")
    }

    fn streaming_http_client(
        &self,
        _connect_timeout: Duration,
        _idle_timeout: Duration,
    ) -> Result<reqwest::Client, String> {
        unreachable!("the probe must not build a client for a missing credential")
    }

    async fn user_agent(&self) -> Result<String, String> {
        unreachable!("the probe must not resolve a UA for a missing credential")
    }
}
