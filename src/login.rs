//! Portal and gateway sign-in. Runs as the desktop user and hands the finished
//! session to the root service.
use crate::{
    browser,
    protocol::{Identity, Request},
    tunnel,
};
use anyhow::{Context, bail};
use gpapi::{
    auth::AuthenticationCancelled,
    credential::{AuthCookieCredential, Credential, PasswordCredential},
    error::PortalError,
    gateway::{
        Gateway as PortalGateway, GatewayLogin, GatewayLoginClient, GatewayLoginContext,
        GatewaySelection,
    },
    gp_params::GpParams,
    os_profile::{ClientOs, OsProfile},
    portal::{Prelogin, PreloginOptions, discovery::discover, prelogin},
    process::auth_launcher::SamlAuthLauncher,
    session::{SessionMode, desktop::GatewaySessions},
};
use serde::{Deserialize, Serialize};
use std::fmt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gateway {
    pub label: String,
    pub address: String,
}
impl From<&PortalGateway> for Gateway {
    fn from(gateway: &PortalGateway) -> Self {
        Self {
            label: gateway.to_string(),
            address: gateway.server().into(),
        }
    }
}

/// Typed text that may be a password. Messages can appear in diagnostics.
#[derive(Clone, Default, PartialEq)]
pub struct Secret(pub String);
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[hidden]")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub label: String,
    pub hidden: bool,
}

#[derive(Clone, Debug)]
pub enum Event {
    Stage(String),
    Fields {
        message: String,
        fields: Vec<Field>,
    },
    /// The portal's gateways. `choose` asks the user to pick one.
    Gateways {
        list: Vec<Gateway>,
        choose: bool,
    },
    Finished(Result<(), String>),
}

#[derive(Clone, Debug)]
pub enum Answer {
    Fields(Vec<Secret>),
    Gateway(usize),
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub server: String,
    pub direct: bool,
    pub automatic: bool,
    pub gateway: String,
    pub browser: bool,
    pub hip: bool,
    pub no_dtls: bool,
}

pub async fn run(
    options: Options,
    events: UnboundedSender<Event>,
    answers: UnboundedReceiver<Answer>,
    cancel: CancellationToken,
) {
    let mut login = match Login::new(options, events.clone(), answers, cancel).await {
        Ok(login) => login,
        Err(error) => {
            let _ = events.send(Event::Finished(Err(describe(&error))));
            return;
        }
    };
    let result = login.connect().await.map_err(|error| describe(&error));
    // Sign out of gateways that did not become the tunnel.
    std::mem::take(&mut login.sessions).logout().await;
    let _ = events.send(Event::Finished(result));
}

fn describe(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    // Servers send a short code, or nothing at all, which upstream shows as "<none>".
    if text.contains("auth-failed") {
        "The username, password or code was not accepted.".into()
    } else if text.ends_with("error: <none>") {
        "The server rejected the sign-in without giving a reason.".into()
    } else {
        text
    }
}

struct Login {
    options: Options,
    events: UnboundedSender<Event>,
    answers: UnboundedReceiver<Answer>,
    cancel: CancellationToken,
    profile: OsProfile,
    external_browser: bool,
    sessions: GatewaySessions,
}

/// What the portal decides about the gateway sign-in.
struct Policy {
    portal: String,
    cookie: Option<AuthCookieCredential>,
    browser_allowed: bool,
    extend: bool,
}

impl Login {
    async fn new(
        options: Options,
        events: UnboundedSender<Event>,
        answers: UnboundedReceiver<Answer>,
        cancel: CancellationToken,
    ) -> anyhow::Result<Self> {
        let profile = tokio::task::spawn_blocking(|| {
            gpapi::os_profile::desktop::collect_profile(OsProfile::builder(ClientOs::Linux), None)
        })
        .await?;
        Ok(Self {
            // Without gpauth, the browser is the only way to complete web sign-in.
            external_browser: options.browser || !browser::gpauth_installed(),
            options,
            events,
            answers,
            cancel,
            profile,
            sessions: GatewaySessions::default(),
        })
    }

    fn stage(&self, text: impl Into<String>) {
        let _ = self.events.send(Event::Stage(text.into()));
    }

    async fn answer(&mut self, question: Event) -> anyhow::Result<Answer> {
        // Drop answers to an earlier question, such as a double click.
        while self.answers.try_recv().is_ok() {}
        let _ = self.events.send(question);
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(AuthenticationCancelled.into()),
            answer = self.answers.recv() => answer.ok_or_else(|| AuthenticationCancelled.into()),
        }
    }

    async fn ask(&mut self, message: String, fields: Vec<Field>) -> anyhow::Result<Vec<String>> {
        let count = fields.len();
        match self.answer(Event::Fields { message, fields }).await? {
            Answer::Fields(values) if values.len() == count => {
                Ok(values.into_iter().map(|secret| secret.0).collect())
            }
            _ => bail!("The sign-in form was not completed."),
        }
    }

    fn params(&self, gateway: bool) -> GpParams {
        let mut params = GpParams::builder(self.profile.clone()).build();
        params.set_is_gateway(gateway);
        params
    }

    async fn prelogin(
        &self,
        server: &str,
        gateway: bool,
        browser_allowed: bool,
    ) -> anyhow::Result<Prelogin> {
        let options = PreloginOptions::default()
            .external_browser_requested(self.external_browser)
            .gateway_external_browser_allowed(browser_allowed);
        let params = self.params(gateway);
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(AuthenticationCancelled.into()),
            result = prelogin(server, &params, options) => result,
        }
    }

    async fn connect(&mut self) -> anyhow::Result<()> {
        let server = self.options.server.clone();
        if self.options.direct {
            return self.connect_direct(&server).await;
        }
        match self.connect_portal(&server).await {
            // Some addresses are gateways only. A failed request says nothing about that.
            Err(error)
                if matches!(
                    error.downcast_ref::<PortalError>(),
                    Some(PortalError::PreloginError(_) | PortalError::ConfigError(_))
                ) =>
            {
                self.stage("Trying the address as a gateway…");
                // The first error explains more if the address is not a gateway either.
                match self.prelogin(&server, true, true).await {
                    Ok(_) => self.connect_direct(&server).await,
                    Err(_) => Err(error),
                }
            }
            result => result,
        }
    }

    async fn connect_direct(&mut self, server: &str) -> anyhow::Result<()> {
        let gateway = PortalGateway::new(server.into(), server.into());
        let policy = Policy {
            portal: server.into(),
            cookie: None,
            browser_allowed: true,
            extend: false,
        };
        self.connect_gateway(&gateway, &policy, None).await
    }

    async fn connect_portal(&mut self, portal: &str) -> anyhow::Result<()> {
        self.stage("Contacting the portal…");
        let page = self.prelogin(portal, false, false).await?;
        let credential = self.credential(&page, portal, false).await?;
        self.stage("Signing in to the portal…");
        let mut config = discover(portal, &credential, &self.params(false), &self.cancel).await?;
        if self.cancel.is_cancelled() {
            return Err(AuthenticationCancelled.into());
        }
        config.sort_gateways(page.region());

        let gateways: Vec<PortalGateway> = config.gateways().into_iter().cloned().collect();
        if gateways.is_empty() {
            bail!("The portal did not offer any gateways.");
        }
        let list: Vec<Gateway> = gateways.iter().map(Gateway::from).collect();
        let wanted = self.options.gateway.trim().to_owned();
        let choose = !self.options.automatic && wanted.is_empty() && gateways.len() > 1;
        let selection = if wanted.is_empty() || self.options.automatic {
            GatewaySelection::Auto
        } else {
            GatewaySelection::Manual
        };
        let mut candidates = if choose {
            match self.answer(Event::Gateways { list, choose }).await? {
                Answer::Gateway(index) if index < gateways.len() => vec![gateways[index].clone()],
                _ => bail!("Choose one of the listed gateways."),
            }
        } else {
            let _ = self.events.send(Event::Gateways { list, choose });
            if wanted.is_empty() || self.options.automatic {
                gateways
            } else {
                vec![
                    config
                        .find_gateway(&wanted)
                        .cloned()
                        .with_context(|| format!("The portal does not offer {wanted}."))?,
                ]
            }
        };
        if !self.options.automatic {
            candidates.truncate(1);
        }

        let cookie = config.auth_cookie().clone();
        let policy = Policy {
            portal: portal.into(),
            cookie: Some(match credential.password() {
                Some(password) => cookie.with_password(password),
                None => cookie,
            }),
            browser_allowed: config.default_browser().unwrap_or(false) || self.external_browser,
            extend: config.allow_extend_session().unwrap_or(false),
        };
        let mut last = None;
        for gateway in &candidates {
            let context = GatewayLoginContext::new(gateway, selection)
                .with_connect_method(config.connect_method());
            match self.connect_gateway(gateway, &policy, Some(context)).await {
                Ok(()) => return Ok(()),
                Err(error) if self.cancel.is_cancelled() => return Err(error),
                // For example, the user declined the administrator prompt.
                Err(error)
                    if error
                        .downcast_ref::<tunnel::Error>()
                        .is_some_and(|e| !e.retryable) =>
                {
                    return Err(error);
                }
                Err(error) => {
                    log::warn!("Gateway {} failed: {error:#}", gateway.server());
                    last = Some(error);
                }
            }
        }
        let error = last.expect("at least one gateway was tried");
        if candidates.len() > 1 {
            bail!("No gateway could be reached. Last error: {error:#}");
        }
        Err(error)
    }

    async fn credential(
        &mut self,
        page: &Prelogin,
        server: &str,
        browser_allowed: bool,
    ) -> anyhow::Result<Credential> {
        let gateway = page.is_gateway();
        match page {
            Prelogin::Standard(page) => {
                let label = |text: &str, fallback: &str| {
                    let text = text.trim();
                    if text.is_empty() { fallback } else { text }.to_owned()
                };
                let fields = vec![
                    Field {
                        label: label(page.label_username(), "Username"),
                        hidden: false,
                    },
                    Field {
                        label: label(page.label_password(), "Password"),
                        hidden: true,
                    },
                ];
                let values = self.ask(page.auth_message().trim().into(), fields).await?;
                Ok(PasswordCredential::new(&values[0], &values[1]).into())
            }
            Prelogin::Saml(page) => {
                let external = self.external_browser
                    && page.support_default_browser()
                    && (!gateway || browser_allowed);
                if external {
                    self.stage("Finish signing in with your browser…");
                    return tokio::select! {
                        biased;
                        _ = self.cancel.cancelled() => Err(AuthenticationCancelled.into()),
                        result = browser::sign_in(page.saml_request()) => result,
                    };
                }
                if !browser::gpauth_installed() {
                    bail!(
                        "This server needs an embedded sign-in window. Install globalprotect-openconnect, which provides gpauth, and try again."
                    );
                }
                self.stage("Finish signing in in the other window…");
                SamlAuthLauncher::new(server)
                    .gateway(gateway)
                    .saml_request(page.saml_request())
                    .os_profile(&self.profile)
                    .cancellation(&self.cancel)
                    .launch()
                    .await
            }
        }
    }

    async fn connect_gateway(
        &mut self,
        gateway: &PortalGateway,
        policy: &Policy,
        context: Option<GatewayLoginContext>,
    ) -> anyhow::Result<()> {
        let server = gateway.server().to_owned();
        self.stage(format!("Signing in to {}…", gateway.name()));
        let page = self.prelogin(&server, true, policy.browser_allowed).await?;

        let mut login = None;
        if let Some(cookie) = policy
            .cookie
            .as_ref()
            .filter(|cookie| cookie.can_authenticate_gateway())
        {
            let credential = Credential::from(cookie);
            match self.login(gateway, &credential, context.as_ref()).await {
                Ok(done) => login = Some(done),
                Err(error)
                    if self.cancel.is_cancelled()
                        || error
                            .downcast_ref::<gpapi::gateway::GatewayLoginProtocolError>()
                            .is_some() =>
                {
                    return Err(error);
                }
                Err(error) => log::info!("The portal sign-in was not accepted: {error:#}"),
            }
        }
        let (cookie, mode, credential) = match login {
            Some(login) => login,
            None => {
                let credential = self
                    .credential(&page, &server, policy.browser_allowed)
                    .await?;
                self.stage(format!("Signing in to {}…", gateway.name()));
                self.login(gateway, &credential, context.as_ref()).await?
            }
        };
        if mode != SessionMode::Tunnel {
            bail!(
                "This network reaches {} without a VPN tunnel, so there is nothing to connect.",
                gateway.name()
            );
        }

        self.stage("Starting the VPN tunnel…");
        let identity = self.profile.host_identity();
        let request = Request {
            portal: policy.portal.clone(),
            gateway: server.clone(),
            label: gateway.name().into(),
            cookie,
            identity: Identity {
                computer: identity.computer().into(),
                host_id: identity.host_id().into(),
                serialno: identity.serialno().into(),
                mac_addr: identity.mac_addr().into(),
            },
            hip: self.options.hip,
            no_dtls: self.options.no_dtls,
            credential: policy.extend.then_some(credential),
        };
        tunnel::connect(&request, &self.cancel).await?;
        // OpenConnect now owns this session and signs out when it stops.
        self.sessions.relinquish_gateway(&server);
        Ok(())
    }

    async fn login(
        &mut self,
        gateway: &PortalGateway,
        credential: &Credential,
        context: Option<&GatewayLoginContext>,
    ) -> anyhow::Result<(String, SessionMode, Credential)> {
        let mut client = GatewayLoginClient::new(gateway.server(), self.params(true))?;
        loop {
            match client.login(credential, context, &self.cancel).await? {
                GatewayLogin::Authenticated(session) => {
                    let result = (session.cookie().into(), session.mode(), credential.clone());
                    self.sessions
                        .register_login(gateway.clone(), session, &client);
                    if self.cancel.is_cancelled() {
                        return Err(AuthenticationCancelled.into());
                    }
                    return Ok(result);
                }
                GatewayLogin::Mfa(message, input) => {
                    let field = Field {
                        label: "Code".into(),
                        hidden: true,
                    };
                    let values = self.ask(message, vec![field]).await?;
                    self.stage("Checking the code…");
                    client.respond_mfa(&input, &values[0]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explains_server_codes() {
        let text = |error: &'static str| describe(&anyhow::anyhow!(error));
        assert!(text("Portal config error: auth-failed").contains("password"));
        assert!(text("Gateway login error: <none>").contains("rejected"));
        assert_eq!(text("Network down"), "Network down");
    }
}
