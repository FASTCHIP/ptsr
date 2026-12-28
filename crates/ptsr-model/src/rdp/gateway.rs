//! A saved RD Gateway route. The endpoint and its independent leaf pin are
//! stored together so an unfinished edit can never silently become a direct
//! connection. This type carries no credentials and no target identity.

/// Shared by the route editor and the connection failure shown after consent.
pub fn pin_consent_limitation(lang: crate::Language) -> &'static str {
    lang.text(
        "Укажите отдельное имя пользователя шлюза. До входа клиент проверяет цепочку, имя и закреплённый отпечаток. Дополнительный запрос согласия от шлюза отклоняется.",
        "Specify a separate gateway username. The client checks the chain, name and pinned fingerprint before sign-in. An additional gateway consent request is declined.",
    )
}

/// The profile uses Copy options. Keep the editable endpoint and independent
/// leaf pin together; an incomplete edit must never turn into a direct route.
#[derive(Clone, Copy, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Gateway {
    endpoint: [u8; 332],
    require_login: bool,
    system_http: bool,
    identity: [u8; 128],
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("require_login", &self.require_login)
            .finish_non_exhaustive()
    }
}

impl Default for Gateway {
    fn default() -> Self {
        Self {
            endpoint: [0; 332],
            require_login: false,
            system_http: false,
            identity: [0; 128],
        }
    }
}

impl Gateway {
    pub fn requires_login(&self) -> bool {
        self.require_login
    }

    /// Independent of target NLA and of the spelling of the gateway username.
    pub fn system_http(&self) -> bool {
        self.system_http
    }

    /// An explicit policy edit only. Legacy routes never opt in by inference.
    pub fn set_system_http(&mut self, enabled: bool) {
        self.system_http = enabled;
        self.require_login |= enabled;
    }

    pub fn set_required(&mut self, required: bool) {
        if self.system_http && !required {
            return;
        }
        self.require_login = required;
        if !required {
            self.identity.fill(0);
        }
    }

    /// Profile metadata only. Never infer this name from the target or OS.
    pub fn identity(&self) -> &str {
        std::str::from_utf8(&self.identity)
            .unwrap()
            .trim_end_matches('\0')
    }

    pub fn set_identity(&mut self, name: &str) -> bool {
        self.require_login = true;
        self.identity.fill(0);
        if name.len() > self.identity.len()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-@\\".contains(&b))
        {
            return false;
        }
        self.identity[..name.len()].copy_from_slice(name.as_bytes());
        true
    }

    pub fn edit_endpoint(&mut self, value: &str) {
        self.endpoint = Self::draft(value).unwrap_or_default().endpoint;
    }

    pub fn draft(text: &str) -> Option<Self> {
        if text.len() > 331 || !text.is_ascii() || text.bytes().any(|b| b.is_ascii_control()) {
            return None;
        }
        let mut value = Self::default();
        value.endpoint[..text.len()].copy_from_slice(text.as_bytes());
        Some(value)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.endpoint)
            .unwrap()
            .trim_end_matches('\0')
    }

    pub fn parts(&self) -> Option<(&str, u16, &str)> {
        let (endpoint, pin) = self.as_str().split_once(' ')?;
        let pin = pin.strip_prefix("SHA256:").unwrap_or(pin);
        let (host, port) = endpoint.rsplit_once(':')?;
        let port = port.parse::<u16>().ok()?;
        if port == 0
            || pin.len() != 64
            || !pin.bytes().all(|b| b.is_ascii_hexdigit())
            || host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return None;
        }
        Some((host, port, pin))
    }

    /// A saved route must name its gateway and pin. An edited draft may remain
    /// incomplete in the form, but it can never be written to a profile.
    pub fn is_complete(&self) -> bool {
        self.parts().is_some_and(|(host, _, _)| {
            !self.system_http
                || (self.require_login
                    && super::Nla::SystemKerberosOnly.valid_for(host, self.identity()))
        })
    }
}

impl From<Gateway> for String {
    fn from(value: Gateway) -> Self {
        if value.system_http {
            format!("kerberos!{}!{}", value.identity(), value.as_str())
        } else if !value.identity().is_empty() {
            format!("named!{}!{}", value.identity(), value.as_str())
        } else if value.require_login {
            format!("login!{}", value.as_str())
        } else {
            value.as_str().to_owned()
        }
    }
}

impl TryFrom<String> for Gateway {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        // '!' is not legal in a host, so older readers reject this policy.
        let strict = value.strip_prefix("kerberos!");
        if let Some(named) = strict.or_else(|| value.strip_prefix("named!")) {
            let (name, address) = named.split_once('!').ok_or("invalid gateway identity")?;
            let mut route = Self::draft(address)
                .filter(|g| g.parts().is_some())
                .ok_or("invalid RD Gateway")?;
            if name.is_empty() || !route.set_identity(name) {
                return Err("invalid gateway identity");
            }
            route.set_system_http(strict.is_some());
            if !route.is_complete() {
                return Err("invalid gateway Kerberos policy");
            }
            return Ok(route);
        }
        let endpoint = value.strip_prefix("login!");
        let mut route = Self::draft(endpoint.unwrap_or(&value))
            .filter(|g| g.parts().is_some())
            .ok_or("invalid RD Gateway")?;
        route.require_login = endpoint.is_some();
        Ok(route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a2_gateway_kerberos_requires_an_explicit_saved_grant() {
        let endpoint = format!("gw.invalid:443 {}", "35".repeat(32));
        let legacy = Gateway::try_from(format!("named!edge@LAB.INVALID!{endpoint}")).unwrap();
        assert!(!legacy.system_http());
        let mut strict = legacy;
        strict.set_system_http(true);
        assert_ne!(strict, legacy);
        strict.set_required(false);
        assert!(strict.requires_login() && strict.is_complete());
        let encoded = String::from(strict);
        assert_eq!(encoded, format!("kerberos!edge@LAB.INVALID!{endpoint}"));
        assert_eq!(Gateway::try_from(encoded), Ok(strict));
        for invalid in ["edge", "", "LAB\\edge", "edge@LAB", "edge@a@b.invalid"] {
            assert!(strict.set_identity(invalid));
            assert!(strict.system_http() && !strict.is_complete());
            assert!(Gateway::try_from(String::from(strict)).is_err());
        }
        assert!(strict.set_identity(legacy.identity()));
        strict.edit_endpoint(&endpoint.replace("gw.invalid", "127.0.0.1"));
        assert!(strict.system_http() && !strict.is_complete());
        strict.edit_endpoint(&endpoint);
        strict.set_system_http(false);
        assert_eq!(strict, legacy);
    }

    #[test]
    fn gateway_identity_is_separate_and_cannot_downgrade_on_invalid_edit() {
        let endpoint = format!("gw.invalid:443 {}", "35".repeat(32));
        let mut route = Gateway::try_from(endpoint.clone()).unwrap();
        assert!(route.set_identity(r"LAB\synthetic-edge"));
        assert_eq!(Gateway::try_from(String::from(route)), Ok(route));
        assert!(!format!("{route:?}").contains("synthetic-edge"));
        let prior = route;
        assert!(route.set_identity("other@lab.invalid"));
        assert_ne!(route, prior);
        for bad in ["edge!name", "user:pass", "a\rb", &"x".repeat(129)] {
            assert!(!route.set_identity(bad));
            assert!(route.requires_login() && route.identity().is_empty());
            assert!(Gateway::try_from(format!("named!{bad}!{endpoint}")).is_err());
        }
        assert!(Gateway::try_from(format!("named!!{endpoint}")).is_err());
    }

    #[test]
    fn gateway_consent_debug_omits_destination_and_decision() {
        let fingerprint = "synthetic-pin".to_owned();
        let event = crate::Event::GatewayTrust {
            pane: 33,
            request: 17,
            host: "edge.invalid".into(),
            port: 443,
            fingerprint: fingerprint.clone(),
            name_mismatch: None,
        };
        let answer = crate::Command::AnswerGatewayTrust {
            pane: 33,
            request: 17,
            fingerprint,
            accept: false,
        };
        assert_eq!(format!("{event:?}"), "GatewayTrust");
        assert_eq!(format!("{answer:?}"), "AnswerGatewayTrust");
    }

    #[test]
    fn gateway_required_login_is_bound_to_the_route() {
        let original = format!("gw.invalid:443 {}", "35".repeat(32));
        let route = Gateway::try_from(original.clone()).unwrap();
        assert!(!route.require_login);
        assert_eq!(String::from(route), original);
        let mut restricted = route;
        restricted.require_login = true;
        assert_ne!(route, restricted);
        assert_eq!(Gateway::try_from(String::from(restricted)), Ok(restricted));
        assert!(Gateway::try_from(format!("unknown!{original}")).is_err());
    }

    #[test]
    fn gateway_requires_an_explicit_endpoint_and_pin() {
        assert!(super::super::Options::default().rd_gateway.is_none());
        let pin = "ab".repeat(32);
        let g = Gateway::try_from(format!("gw.invalid:443 SHA256:{pin}")).unwrap();
        assert_eq!(g.parts(), Some(("gw.invalid", 443, pin.as_str())));
        for host in ["", "user@gw", "a/b", "a\r\nb", "-a", "a..b"] {
            assert!(Gateway::try_from(format!("{host}:443 {pin}")).is_err());
        }
        assert!(Gateway::try_from(format!("gw:0 {pin}")).is_err());
        assert!(Gateway::try_from("gw:443".to_owned()).is_err());
    }
}
