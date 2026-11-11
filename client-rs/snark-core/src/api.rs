// SPDX-License-Identifier: Apache-2.0
use crate::types::*;
use crate::{is_vm_id, Config, Error, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::Value;
use std::io::BufReader;
use std::sync::Arc;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Blocking client for the snarkd API. Cheap to clone (shares the connection pool).
#[derive(Clone)]
pub struct Api {
    pub config: Config,
    agent: ureq::Agent,
    /// Overall per-request deadline, replacing the wait-based default.
    timeout: Option<Duration>,
}

impl Api {
    pub fn new(config: Config) -> Result<Api> {
        Api::build(config, None)
    }

    /// Cap every request, connect included, at `timeout`.
    pub fn with_timeout(self, timeout: Duration) -> Result<Api> {
        Api::build(self.config, Some(timeout))
    }

    fn build(config: Config, timeout: Option<Duration>) -> Result<Api> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::msg(format!("tls: {e}")))?;
        let tls = if config.insecure {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
                .with_no_client_auth()
        } else {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            if let Some(p) = &config.cacert {
                let f = std::fs::File::open(p)
                    .map_err(|e| Error::msg(format!("cacert {}: {e}", p.display())))?;
                for cert in rustls_pemfile::certs(&mut BufReader::new(f)) {
                    let cert =
                        cert.map_err(|e| Error::msg(format!("cacert {}: {e}", p.display())))?;
                    roots
                        .add(cert)
                        .map_err(|e| Error::msg(format!("cacert {}: {e}", p.display())))?;
                }
            }
            builder.with_root_certificates(roots).with_no_client_auth()
        };
        let agent = ureq::AgentBuilder::new()
            .tls_config(Arc::new(tls))
            // ureq lets the agent's connect timeout replace the request deadline while
            // connecting, so it must not exceed `timeout`
            .timeout_connect(timeout.map_or(CONNECT_TIMEOUT, |t| t.min(CONNECT_TIMEOUT)))
            .user_agent(concat!("snark/", env!("CARGO_PKG_VERSION")))
            .build();
        Ok(Api {
            config,
            agent,
            timeout,
        })
    }

    /// Returns (status, body). Non-2xx responses become `Err` with the server's error message.
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        wait: u64,
    ) -> Result<(u16, String)> {
        let url = format!("{}{}", self.config.url, path);
        let req = self
            .agent
            .request(method, &url)
            .set("Authorization", &format!("Bearer {}", self.config.token))
            .timeout(self.timeout.unwrap_or(Duration::from_secs(wait + 30)));
        let res = match body {
            Some(b) => req.send_json(b.clone()),
            None => req.call(),
        };
        let (code, text) = match res {
            Ok(r) => (
                r.status(),
                r.into_string().map_err(|e| Error::msg(e.to_string()))?,
            ),
            Err(ureq::Error::Status(code, r)) => {
                let retry = r.header("Retry-After").and_then(|v| v.parse().ok());
                let text = r.into_string().unwrap_or_default();
                let message = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
                    .unwrap_or_else(|| text.trim().chars().take(300).collect());
                return Err(Error {
                    status: Some(code),
                    message,
                    retry_after: retry,
                });
            }
            Err(ureq::Error::Transport(t)) => {
                let s = t.to_string();
                let hint = if s.contains("UnknownIssuer") {
                    " (self-signed server? pass --cacert cert.pem / SNARK_CACERT)"
                } else if s.contains("CaUsedAsEndEntity") {
                    " (server cert is a CA cert; regenerate it with CA:FALSE, or use --insecure)"
                } else {
                    ""
                };
                return Err(Error::msg(format!(
                    "cannot reach {}: {s}{hint}",
                    self.config.url
                )));
            }
        };
        Ok((code, text))
    }

    fn json(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        wait: u64,
    ) -> Result<(u16, Value)> {
        let (code, text) = self.call(method, path, body, wait)?;
        let v = serde_json::from_str(&text)
            .map_err(|e| Error::msg(format!("bad JSON from server: {e}")))?;
        Ok((code, v))
    }

    fn vm_from(v: &Value) -> Result<Vm> {
        serde_json::from_value(v.get("vm").cloned().unwrap_or(Value::Null))
            .map_err(|e| Error::msg(format!("unexpected response: {e}")))
    }

    pub fn health(&self) -> Result<()> {
        self.call("GET", "/healthz", None, 0).map(|_| ())
    }

    pub fn images(&self) -> Result<Images> {
        let (_, v) = self.json("GET", "/v1/images", None, 0)?;
        serde_json::from_value(v).map_err(|e| Error::msg(e.to_string()))
    }

    pub fn list(&self) -> Result<Vec<Vm>> {
        let (_, v) = self.json("GET", "/v1/vms", None, 0)?;
        let mut vms: Vec<Vm> =
            serde_json::from_value(v.get("vms").cloned().unwrap_or(Value::Array(vec![])))
                .map_err(|e| Error::msg(e.to_string()))?;
        vms.sort_by(|a, b| {
            a.created_at
                .partial_cmp(&b.created_at)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(vms)
    }

    /// `wait` > 0 long-polls until the VM leaves a transitional state (or the wait elapses).
    pub fn get(&self, id: &str, wait: u64) -> Result<Vm> {
        let (_, v) = self.json("GET", &format!("/v1/vms/{id}?wait={wait}"), None, wait)?;
        Self::vm_from(&v)
    }

    /// `wait` = Some(secs): block until running/failed (sync). None: return immediately (async job).
    pub fn create(&self, req: &CreateRequest, wait: Option<u64>) -> Result<CreateOutcome> {
        let body = serde_json::to_value(req).map_err(|e| Error::msg(e.to_string()))?;
        let w = wait.unwrap_or(0);
        let path = if w > 0 {
            format!("/v1/vms?wait={w}")
        } else {
            "/v1/vms".to_string()
        };
        let (_, v) = self.json("POST", &path, Some(&body), w)?;
        let vm = Self::vm_from(&v)?;
        match v.get("credentials") {
            Some(c) if !c.is_null() => Ok(CreateOutcome::Ready {
                vm,
                credentials: serde_json::from_value(c.clone())
                    .map_err(|e| Error::msg(e.to_string()))?,
            }),
            _ => Ok(CreateOutcome::Pending(vm)),
        }
    }

    /// 409 until the VM is running; `wait` long-polls first.
    pub fn credentials(&self, id: &str, wait: u64) -> Result<Credentials> {
        let (_, v) = self.json(
            "GET",
            &format!("/v1/vms/{id}/credentials?wait={wait}"),
            None,
            wait,
        )?;
        serde_json::from_value(v).map_err(|e| Error::msg(e.to_string()))
    }

    pub fn console(&self, id: &str) -> Result<String> {
        Ok(self
            .call("GET", &format!("/v1/vms/{id}/console"), None, 0)?
            .1)
    }

    pub fn start(&self, id: &str) -> Result<Vm> {
        Self::vm_from(
            &self
                .json("POST", &format!("/v1/vms/{id}/start"), None, 0)?
                .1,
        )
    }

    /// `POST /v1/vms/{id}/environment`: seed `add` and drop the names in `rm` from the VM's
    /// `/etc/environment`, over ssh when it runs and over its disk image when it does not.
    pub fn update_env(&self, id: &str, add: &[String], rm: &[String]) -> Result<Vm> {
        let body = serde_json::json!({"add": add, "rm": rm});
        Self::vm_from(
            &self
                .json("POST", &format!("/v1/vms/{id}/environment"), Some(&body), 0)?
                .1,
        )
    }

    pub fn stop(&self, id: &str) -> Result<Vm> {
        Self::vm_from(&self.json("POST", &format!("/v1/vms/{id}/stop"), None, 0)?.1)
    }

    pub fn delete(&self, id: &str) -> Result<Vm> {
        Self::vm_from(&self.json("DELETE", &format!("/v1/vms/{id}"), None, 0)?.1)
    }

    pub fn egress(&self, id: &str) -> Result<EgressInfo> {
        let (_, v) = self.json("GET", &format!("/v1/vms/{id}/egress"), None, 0)?;
        serde_json::from_value(v).map_err(|e| Error::msg(format!("unexpected response: {e}")))
    }

    /// Returns the grant (new, or the existing identical one with its expiry renewed) and the
    /// VM's updated egress info.
    pub fn grant(&self, id: &str, req: &GrantRequest) -> Result<(EgressGrant, EgressInfo)> {
        let body = serde_json::to_value(req).map_err(|e| Error::msg(e.to_string()))?;
        let (_, v) = self.json("POST", &format!("/v1/vms/{id}/egress"), Some(&body), 0)?;
        let grant = serde_json::from_value(v.get("grant").cloned().unwrap_or(Value::Null))
            .map_err(|e| Error::msg(format!("unexpected response: {e}")))?;
        let info = serde_json::from_value(v).map_err(|e| Error::msg(e.to_string()))?;
        Ok((grant, info))
    }

    /// Revoke one grant, or all of the VM's grants with `None`.
    pub fn revoke(&self, id: &str, grant_id: Option<&str>) -> Result<EgressInfo> {
        let path = match grant_id {
            Some(g) => format!("/v1/vms/{id}/egress/{g}"),
            None => format!("/v1/vms/{id}/egress"),
        };
        let (_, v) = self.json("DELETE", &path, None, 0)?;
        serde_json::from_value(v).map_err(|e| Error::msg(e.to_string()))
    }

    pub fn whoami(&self) -> Result<Whoami> {
        let (_, v) = self.json("GET", "/v1/whoami", None, 0)?;
        serde_json::from_value(v).map_err(|e| Error::msg(format!("unexpected response: {e}")))
    }

    /// Admin only.
    pub fn clients(&self) -> Result<ClientList> {
        let (_, v) = self.json("GET", "/v1/clients", None, 0)?;
        serde_json::from_value(v).map_err(|e| Error::msg(format!("unexpected response: {e}")))
    }

    /// Admin only. `replace` issues a new token to an existing client (the old one stops working).
    pub fn add_client(&self, name: &str, replace: bool) -> Result<NewClient> {
        let body = serde_json::json!({"name": name, "replace": replace});
        let (_, v) = self.json("POST", "/v1/clients", Some(&body), 0)?;
        serde_json::from_value(v).map_err(|e| Error::msg(format!("unexpected response: {e}")))
    }

    /// Admin only. Fails with 409 if the client owns VMs, unless `delete_vms`.
    pub fn remove_client(&self, ident: &str, delete_vms: bool) -> Result<Vec<String>> {
        let path = format!("/v1/clients/{ident}?delete_vms={}", u8::from(delete_vms));
        let (_, v) = self.json("DELETE", &path, None, 0)?;
        Ok(v.get("deleted_vms")
            .and_then(|d| serde_json::from_value(d.clone()).ok())
            .unwrap_or_default())
    }

    /// Admin only. `client` = None gives the VM to the admin.
    pub fn transfer(&self, id: &str, client: Option<&str>) -> Result<Vm> {
        let body = serde_json::json!({ "client": client });
        Self::vm_from(
            &self
                .json("POST", &format!("/v1/vms/{id}/owner"), Some(&body), 0)?
                .1,
        )
    }

    /// True if the configured token is a client token (not the admin token).
    pub fn is_client_token(&self) -> bool {
        self.config.token.starts_with(CLIENT_TOKEN_PREFIX)
    }

    /// Same server and TLS settings with a different token.
    pub fn with_token(&self, token: &str) -> Result<Api> {
        let mut c = self.config.clone();
        c.token = token.trim().to_string();
        Api::new(c)
    }

    /// Accept a VM id, a unique VM name, or a unique id/name prefix.
    pub fn resolve(&self, ident: &str) -> Result<String> {
        if is_vm_id(ident) {
            return Ok(ident.to_string());
        }
        let vms = self.list()?;
        crate::match_vm(ident, vms.iter().map(|v| (v.id.as_str(), v.name())))
    }
}

/// `--insecure`: accept any server certificate (signatures are still checked).
#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
