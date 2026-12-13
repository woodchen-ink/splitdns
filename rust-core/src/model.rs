use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Credential {
    pub id: i64,
    pub created_at: String,
    pub updated_at: String,
    pub kind: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub api_token: String,
    #[serde(skip_serializing)]
    pub secret_id: String,
    #[serde(skip_serializing)]
    pub secret_key: String,
    pub has_secret: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Origin {
    pub id: i64,
    pub created_at: String,
    pub updated_at: String,
    pub name: String,
    pub kind: String,
    pub value: String,
    pub address: String,
    pub sni: String,
    pub note: String,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Hostname {
    pub id: i64,
    pub created_at: String,
    pub updated_at: String,
    pub hostname: String,
    pub parent_zone: String,
    pub saas_zone: String,
    pub dnspod_domain: String,
    pub cf_credential_id: i64,
    pub saas_credential_id: i64,
    pub dnspod_credential_id: i64,
    pub enabled: bool,
    pub note: String,
    pub routes: Vec<Route>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Route {
    pub id: i64,
    pub hostname_id: i64,
    pub line: String,
    pub origin_id: i64,
    pub kind: String,
    pub value: String,
    pub address: String,
    pub sni: String,
    pub origin: Option<Origin>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Plan {
    pub id: i64,
    pub created_at: String,
    pub updated_at: String,
    pub hostname_id: i64,
    pub kind: String,
    pub status: String,
    pub steps: Vec<Step>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Step {
    pub id: i64,
    pub plan_id: i64,
    pub seq: i64,
    pub key: String,
    pub title: String,
    pub instruction: String,
    pub mode: String,
    pub status: String,
    pub eta_seconds: i64,
    pub started_at: Option<String>,
    pub done_at: Option<String>,
    pub last_checked_at: Option<String>,
    pub last_error: String,
    pub verifiable: bool,
}

impl Hostname {
    pub fn delegated(&self) -> bool {
        !self.parent_zone.is_empty()
    }
    pub fn dnspod_zone(&self) -> &str {
        if self.dnspod_domain.is_empty() {
            &self.hostname
        } else {
            &self.dnspod_domain
        }
    }
    pub fn saas_credential(&self) -> i64 {
        if self.saas_credential_id == 0 {
            self.cf_credential_id
        } else {
            self.saas_credential_id
        }
    }
}
impl Origin {
    pub fn needs_sni_route(&self) -> bool {
        !self.sni.is_empty()
    }
}
impl Route {
    pub fn target(&self) -> Option<Origin> {
        if self.origin_id != 0 && self.origin.is_some() {
            return self.origin.clone();
        }
        if self.value.is_empty() && self.kind.is_empty() {
            return None;
        }
        Some(Origin {
            name: format!("{} 线内联落点", self.line),
            kind: self.kind.clone(),
            value: self.value.clone(),
            address: self.address.clone(),
            sni: self.sni.clone(),
            ..Default::default()
        })
    }
}
