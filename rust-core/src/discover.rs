//! Cloud account discovery and origin checks. Keep network I/O outside DB locks.
use crate::{
    db,
    http::{fail, ok, ok_msg},
    model::{Credential, Hostname, Origin},
    providers::{cloudflare as cf, dnspod as dp},
    App,
};
use anyhow::{anyhow, bail, ensure, Result};
use axum::{
    extract::{Path, Query, State},
    response::Response,
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, net::IpAddr};

fn normalize(s: &str) -> String {
    let s = s.trim();
    s.strip_suffix('.').unwrap_or(s).to_lowercase()
}
fn in_zone(host: &str, zone: &str) -> bool {
    let (h, z) = (normalize(host), normalize(zone));
    !z.is_empty() && (h == z || h.ends_with(&format!(".{z}")))
}
fn credential(app: &App, id: i64) -> Result<Credential> {
    db::credential(&app.db.lock(), id).map_err(|e| anyhow!("读取凭据 {id} 失败: {e}"))
}
fn check_kind(c: &Credential, want: &str) -> Result<()> {
    ensure!(
        c.kind == want,
        "凭据 {} 属于 {}, 不能当作 {want} 使用",
        c.name,
        c.kind
    );
    Ok(())
}
fn cf_client(c: &Credential) -> Result<cf::Client> {
    check_kind(c, "cloudflare")?;
    ensure!(!c.api_token.is_empty(), "凭据 {} 未填写 API Token", c.name);
    cf::Client::new(&c.api_token)
}
pub fn cloudflare_client(app: &App, id: i64) -> Result<cf::Client> {
    ensure!(id != 0, "未绑定 cloudflare 凭据");
    cf_client(&credential(app, id)?)
}
pub fn dnspod_client(app: &App, id: i64) -> Result<dp::Client> {
    ensure!(id != 0, "未绑定 dnspod 凭据");
    let c = credential(app, id)?;
    check_kind(&c, "dnspod")?;
    ensure!(
        !c.secret_id.is_empty() && !c.secret_key.is_empty(),
        "凭据 {} 未填写 SecretId / SecretKey",
        c.name
    );
    dp::Client::new(&c.secret_id, &c.secret_key)
}

fn credential_check(c: &Credential) -> Result<Value> {
    match c.kind.as_str() {
        "cloudflare" => {
            ensure!(!c.api_token.is_empty(), "还没填 API Token");
            let client = cf_client(c)?;
            let status = client
                .verify_token()
                .map_err(|e| anyhow!("Token 校验失败: {e}"))?;
            ensure!(status == "active", "Token 状态是 {status:?}, 不可用");
            let zones = client
                .list_zone_names()
                .map_err(|e| anyhow!("Token 有效, 但列不出 zone, 多半缺 Zone:Read 权限: {e}"))?;
            ensure!(
                !zones.is_empty(),
                "Token 有效, 但一个 zone 都看不到, 检查 Token 的作用范围"
            );
            Ok(
                json!({"ok":true,"message":format!("可用, 能看到 {} 个 zone",zones.len()),"scope":zones}),
            )
        }
        "dnspod" => {
            ensure!(
                !c.secret_id.is_empty() && !c.secret_key.is_empty(),
                "还没填 SecretId / SecretKey"
            );
            let count = dp::Client::new(&c.secret_id, &c.secret_key)?
                .count_domains()
                .map_err(|e| {
                    let hint = if e.to_string().contains("AuthFailure") {
                        " (SecretId / SecretKey 不匹配或已停用)"
                    } else {
                        ""
                    };
                    anyhow!("调用失败: {e}{hint}")
                })?;
            Ok(json!({"ok":true,"message":format!("可用, 账号下有 {count} 个域名"),"scope":null}))
        }
        _ => bail!("不认识的平台 {:?}, 没有对应的检测方式", c.kind),
    }
}

#[derive(Clone)]
pub struct Located {
    pub client: cf::Client,
    pub credential_id: i64,
    pub credential_name: String,
    pub zone_id: String,
    pub zone: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ZoneOption {
    zone: String,
    credential_id: i64,
    credential_name: String,
}

#[derive(Default)]
struct Locator {
    zones: Vec<Located>,
    failures: Vec<String>,
}
impl Locator {
    fn load(app: &App) -> Result<Self> {
        let credentials =
            db::credentials(&app.db.lock()).map_err(|e| anyhow!("读取 CF 凭据失败: {e}"))?;
        let mut loc = Self::default();
        let mut success = false;
        for c in credentials.into_iter().filter(|c| c.kind == "cloudflare") {
            let client = match cf_client(&c) {
                Ok(c) => c,
                Err(e) => {
                    loc.failures.push(format!("凭据 {} 不可用 ({e})", c.name));
                    continue;
                }
            };
            let zones = match client.list_zones() {
                Ok(z) => z,
                Err(e) => {
                    loc.failures
                        .push(format!("读取凭据 {} 的 zone 列表失败 ({e})", c.name));
                    continue;
                }
            };
            success = true;
            loc.zones.extend(zones.into_iter().map(|z| Located {
                client: client.clone(),
                credential_id: c.id,
                credential_name: c.name.clone(),
                zone_id: z.id,
                zone: normalize(&z.name),
            }));
        }
        ensure!(
            success || !loc.failures.is_empty(),
            "还没有配置 Cloudflare 凭据"
        );
        ensure!(success, "没有一份 CF 凭据能用: {}", loc.failures.join("; "));
        Ok(loc)
    }
    fn find(&self, host: &str) -> Result<Option<Located>> {
        // Reverse iteration preserves the first credential in a tie.
        let best = self
            .zones
            .iter()
            .rev()
            .filter(|z| in_zone(host, &z.zone))
            .max_by_key(|z| z.zone.len());
        ensure!(
            best.is_some() || self.failures.is_empty(),
            "{}",
            self.failures.join("; ")
        );
        Ok(best.cloned())
    }
}
pub fn locate(app: &App, host: &str) -> Result<Option<Located>> {
    Locator::load(app)?.find(host)
}
fn zones(app: &App, id: i64) -> Result<Vec<ZoneOption>> {
    let mut out: Vec<ZoneOption> = if id == 0 {
        let mut seen = HashSet::new();
        Locator::load(app)?
            .zones
            .into_iter()
            .filter(|z| !z.zone.is_empty() && seen.insert(z.zone.clone()))
            .map(|z| ZoneOption {
                zone: z.zone,
                credential_id: z.credential_id,
                credential_name: z.credential_name,
            })
            .collect()
    } else {
        let c = credential(app, id)?;
        cf_client(&c)?
            .list_zone_names()?
            .into_iter()
            .map(|z| ZoneOption {
                zone: normalize(&z),
                credential_id: c.id,
                credential_name: c.name.clone(),
            })
            .collect()
    };
    out.sort_by(|a, b| a.zone.cmp(&b.zone));
    Ok(out)
}
fn derive_parent(app: &App, id: i64, host: &str) -> Result<ZoneOption> {
    ensure!(!normalize(host).is_empty(), "还没填访问域名");
    let who = if id == 0 {
        "现有的 CF 凭据都"
    } else {
        "这份凭据"
    };
    let best = zones(app, id)?
        .into_iter()
        .filter(|z| in_zone(host, &z.zone))
        .max_by_key(|z| z.zone.len())
        .ok_or_else(|| anyhow!("{who}看不到 {host} 所属的 zone, 确认 Token 的作用范围"))?;
    ensure!(
        best.zone != normalize(host),
        "{host} 本身就是一个 CF zone, 这个工具是拿来委派子域名的"
    );
    Ok(best)
}
pub fn fill_hostname(app: &App, h: &mut Hostname, direct: bool) -> Result<()> {
    if direct {
        h.parent_zone.clear();
        h.cf_credential_id = 0;
        if !in_zone(&h.hostname, &h.dnspod_domain) {
            ensure!(
                h.dnspod_credential_id != 0,
                "直托模式要先选 DNSPod 凭据, 才能确认 {} 托管在哪个域名下",
                h.hostname
            );
            let names = dnspod_client(app, h.dnspod_credential_id)
                .and_then(|c| c.list_domain_names())
                .map_err(|e| anyhow!("读取 DNSPod 域名列表失败: {e}"))?;
            h.dnspod_domain = names
                .into_iter()
                .map(|n| normalize(&n))
                .filter(|n| in_zone(&h.hostname, n))
                .max_by_key(String::len)
                .ok_or_else(|| {
                    anyhow!(
                        "这份腾讯云凭据下没有托管 {} 的域名 —— 直托模式要求根域名已经加进 DNSPod",
                        h.hostname
                    )
                })?;
        }
        if !h.saas_zone.is_empty() && h.saas_credential_id == 0 {
            h.saas_credential_id = locate(app, &h.saas_zone)
                .map_err(|e| anyhow!("定位 SaaS 区 {} 的凭据失败: {e}", h.saas_zone))?
                .ok_or_else(|| {
                    anyhow!(
                        "现有的 CF 凭据都看不到 SaaS 区 {}, 确认 Token 的作用范围",
                        h.saas_zone
                    )
                })?
                .credential_id;
        }
    } else if h.parent_zone.is_empty() || h.cf_credential_id == 0 {
        let z = derive_parent(app, h.cf_credential_id, &h.hostname)?;
        h.parent_zone = z.zone;
        h.cf_credential_id = z.credential_id;
    }
    Ok(())
}
fn saas_origins(app: &App, id: i64, zone: &str) -> Result<Vec<Value>> {
    ensure!(!zone.is_empty(), "没有指定 SaaS 区");
    let cf = cloudflare_client(app, id)?;
    let zid = cf.zone_id_by_name(zone)?;
    let current = cf.get_fallback_origin(&zid).unwrap_or_default().origin;
    Ok(cf.list_records(&zid,"","")?.into_iter().filter(|r|r.proxied)
  .map(|r|json!({"hostname":r.name,"content":r.content,"isCurrent":normalize(&r.name)==normalize(&current)})).collect())
}

fn addresses(raw: &str) -> Vec<&str> {
    raw.split([',', '，', ';', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}
fn record_type(s: &str) -> &'static str {
    match s.trim().parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => "A",
        Ok(IpAddr::V6(_)) => "AAAA",
        _ => "CNAME",
    }
}
fn same_target(a: &str, b: &str) -> bool {
    match (a.trim().parse::<IpAddr>(), b.trim().parse::<IpAddr>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => normalize(a) == normalize(b),
    }
}
fn hostname_target(s: &str) -> bool {
    let parts = addresses(s);
    if parts.len() != 1 {
        return false;
    }
    let v = normalize(parts[0]);
    v.contains('.') && record_type(&v) == "CNAME"
}
fn grey(records: &[cf::DnsRecord]) -> String {
    records
        .iter()
        .filter(|r| !r.proxied)
        .map(|r| r.kind.as_str())
        .collect::<Vec<_>>()
        .join(" / ")
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginDns {
    origin_id: i64,
    zone: String,
    expect: String,
    actual: String,
    level: &'static str,
    message: String,
    can_create: bool,
}
impl OriginDns {
    fn finish(mut self, level: &'static str, msg: String) -> Self {
        self.level = level;
        self.message = msg;
        self
    }
    fn judge(mut self, o: &Origin, records: &[cf::DnsRecord]) -> Self {
        let zone = self.zone.clone();
        let addrs = addresses(&o.address);
        if records.is_empty() {
            if addrs.is_empty() {
                return self.finish(
                    "error",
                    format!(
                        "{zone} 里还没有 {} 这条记录, 而这个回源没填源站 IP, 程序建不出来",
                        normalize(&o.value)
                    ),
                );
            }
            self.can_create = true;
            return self.finish(
                "error",
                format!("{zone} 里还没有这条记录, 流量到了 CF 也转不出去"),
            );
        }
        self.actual = records
            .iter()
            .map(|r| {
                format!(
                    "{} {} → {} ({})",
                    r.kind,
                    r.name,
                    r.content,
                    if r.proxied { "橙云" } else { "灰云" }
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let grey = grey(records);
        if !grey.is_empty() {
            return self.finish(
                "error",
                format!("{grey} 记录是灰云的。CF 要求落点必须是橙云记录, 灰云时回源直接失败"),
            );
        }
        let mut seen = HashSet::new();
        for r in records {
            if !seen.insert(&r.kind) {
                return self.finish(
                    "warn",
                    format!("CF 上有多条 {} 记录, 程序不猜哪条算数, 请自行核对", r.kind),
                );
            }
        }
        for addr in addrs {
            let want = record_type(addr);
            let Some(rec) = records.iter().find(|r| r.kind.eq_ignore_ascii_case(want)) else {
                self.can_create = true;
                return self.finish(
                    "warn",
                    format!("CF 上没有 {want} 记录, 这里登记的源站 IP {addr} 没有落到实处"),
                );
            };
            if !same_target(&rec.content, addr) {
                return self.finish(
                    "warn",
                    format!(
                        "CF 上的 {want} 记录指向 {}, 与这里登记的 {addr} 不一致",
                        rec.content
                    ),
                );
            }
        }
        let msg = if records.len() == 1 {
            "解析已就位".into()
        } else {
            format!(
                "解析已就位 ({} 各一条)",
                records
                    .iter()
                    .map(|r| r.kind.as_str())
                    .collect::<Vec<_>>()
                    .join(" + ")
            )
        };
        self.finish("ok", msg)
    }
}

fn inspect_origins(app: &App) -> Result<Vec<OriginDns>> {
    let origins = db::origins(&app.db.lock())?;
    let loc = std::cell::OnceCell::new();
    Ok(origins
        .iter()
        .map(|o| {
            let mut st = OriginDns {
                origin_id: o.id,
                level: "ok",
                ..Default::default()
            };
            if !hostname_target(&o.value) {
                return st;
            }
            let zone = loc
                .get_or_init(|| Locator::load(app))
                .as_ref()
                .map_err(|e| anyhow!("{e}"))
                .and_then(|l| l.find(&o.value));
            let z = match zone {
                Err(e) => {
                    return st.finish("warn", format!("没能确认这个落点归哪个 CF zone 管: {e}"))
                }
                Ok(None) => return st,
                Ok(Some(z)) => z,
            };
            st.zone = z.zone;
            st.expect = addresses(&o.address)
                .iter()
                .map(|a| format!("{} {} → {a} (橙云)", record_type(a), normalize(&o.value)))
                .collect::<Vec<_>>()
                .join("; ");
            match z.client.list_records(&z.zone_id, &o.value, "") {
                Err(e) => st.finish("warn", format!("读取 CF 上这条记录失败: {e}")),
                Ok(rs) => st.judge(o, &rs),
            }
        })
        .collect())
}

pub fn ensure_origin_record(
    cf: &cf::Client,
    zone_id: &str,
    zone_name: &str,
    o: &Origin,
) -> Result<String> {
    let existing = cf.list_records(zone_id, &o.value, "")?;
    let grey = grey(&existing);
    ensure!(
        grey.is_empty(),
        "{} 的 {grey} 记录是灰云的, 回源落点必须是橙云记录, 请先在 CF 里打开代理",
        o.value
    );
    let addrs = addresses(&o.address);
    ensure!(!existing.is_empty()||!addrs.is_empty(),"{zone_name} 里还没有 {} 这条记录, 请先在回源配置里填上源站 IP, 或自己去 CF 建好这条橙云记录",o.value);
    let mut covered: HashSet<_> = existing
        .iter()
        .map(|r| r.kind.to_ascii_uppercase())
        .collect();
    let mut created = vec![];
    for addr in addrs {
        let kind = record_type(addr);
        if !covered.insert(kind.to_string()) {
            continue;
        }
        cf.create_record(
            zone_id,
            cf::NewRecord {
                kind: kind.into(),
                name: o.value.clone(),
                content: addr.into(),
                proxied: true,
                comment: "splitdns 回源落点".into(),
                ..Default::default()
            },
        )?;
        created.push(format!("{kind} → {addr}"));
    }
    if created.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "已在 {zone_name} 给 {} 建好橙云记录 {}",
        o.value,
        created.join("; ")
    ))
}
fn create_origin(app: &App, id: i64) -> Result<String> {
    let o = db::origin(&app.db.lock(), id).map_err(|e| anyhow!("读取回源 {id} 失败: {e}"))?;
    ensure!(
        hostname_target(&o.value),
        "这个回源的落点是 IP 而不是主机名, CF 上不需要有对应记录"
    );
    ensure!(
        !addresses(&o.address).is_empty(),
        "先给这个回源填上源站 IP, 程序才知道这条记录该指向哪"
    );
    let z = locate(app, &o.value)?.ok_or_else(|| {
        anyhow!(
            "现有的 CF 凭据里没有管辖 {} 的 zone, 确认 Token 的作用范围",
            o.value
        )
    })?;
    let msg = ensure_origin_record(&z.client, &z.zone_id, &z.zone, &o)?;
    if msg.is_empty() {
        return Ok(format!("{} 里的记录已经齐了, 没有重复创建", z.zone));
    }
    Ok(format!(
        "{msg}。CF 那边即刻生效, 回源能不能通还要看源站认不认这个名字"
    ))
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Params {
    credential_id: String,
    hostname: String,
    zone: String,
}
fn id(raw: &str) -> i64 {
    raw.parse::<i64>().unwrap_or_default().max(0)
}
async fn worker(code: i32, f: impl FnOnce() -> Result<Response> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => fail(code, e.to_string()),
        Err(e) => fail(500, e.to_string()),
    }
}
async fn cf_zones(State(app): State<App>, Query(q): Query<Params>) -> Response {
    worker(500, move || zones(&app, id(&q.credential_id)).map(ok)).await
}
async fn parent_zone(State(app): State<App>, Query(q): Query<Params>) -> Response {
    worker(400,move||{
  let z=derive_parent(&app,id(&q.credential_id),&q.hostname)?;
  Ok(ok(json!({"parentZone":z.zone,"credentialId":z.credential_id,"credentialName":z.credential_name})))
 }).await
}
async fn dp_domains(State(app): State<App>, Query(q): Query<Params>) -> Response {
    let id = id(&q.credential_id);
    if id == 0 {
        return fail(400, "缺少有效的 credentialId");
    }
    worker(500, move || {
        dnspod_client(&app, id)?.list_domain_names().map(ok)
    })
    .await
}
async fn origins(State(app): State<App>, Query(q): Query<Params>) -> Response {
    let id = id(&q.credential_id);
    if id == 0 {
        return fail(400, "缺少有效的 credentialId");
    }
    worker(500, move || saas_origins(&app, id, &q.zone).map(ok)).await
}
async fn inspect(State(app): State<App>) -> Response {
    worker(500, move || inspect_origins(&app).map(ok)).await
}
async fn create(State(app): State<App>, Path(raw): Path<String>) -> Response {
    let id = id(&raw);
    if id == 0 {
        return fail(400, "无效的 id");
    }
    worker(400, move || {
        create_origin(&app, id).map(|msg| ok_msg(Value::Null, msg))
    })
    .await
}
async fn check(State(app): State<App>, Path(raw): Path<String>) -> Response {
    let id = id(&raw);
    if id == 0 {
        return fail(400, "无效的 id");
    }
    worker(500, move || {
        let c = credential(&app, id)?;
        Ok(ok(credential_check(&c).unwrap_or_else(
            |e| json!({"ok":false,"message":e.to_string(),"scope":null}),
        )))
    })
    .await
}
pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/discover/cf-zones", get(cf_zones))
        .route("/api/discover/parent-zone", get(parent_zone))
        .route("/api/discover/dnspod-domains", get(dp_domains))
        .route("/api/discover/saas-origins", get(origins))
        .route("/api/origins/dns", get(inspect))
        .route("/api/origins/{id}/dns", post(create))
        .route("/api/credentials/{id}/check", post(check))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origin_judgement_handles_dual_stack_and_grey() {
        let o = Origin {
            address: "192.0.2.10，2001:db8::1".into(),
            ..Default::default()
        };
        let mut rs = vec![cf::DnsRecord {
            kind: "A".into(),
            content: "192.0.2.10".into(),
            proxied: true,
            ..Default::default()
        }];
        assert!(OriginDns::default().judge(&o, &rs).can_create);
        rs.push(cf::DnsRecord {
            kind: "AAAA".into(),
            content: "2001:0db8:0::1".into(),
            proxied: true,
            ..Default::default()
        });
        assert_eq!(OriginDns::default().judge(&o, &rs).level, "ok");
        rs[0].proxied = false;
        let grey = OriginDns::default().judge(&o, &rs);
        assert_eq!(grey.level, "error");
        assert!(!grey.can_create);
    }
    #[test]
    fn zone_boundary_and_partial_failure() {
        assert!(in_zone("foo.Example.org.", "example.org"));
        assert!(!in_zone("badexample.org", "example.org"));
        let mut loc = Locator::default();
        loc.failures.push("denied".into());
        assert!(loc.find("foo.example.org").is_err());
        for (id, name) in [
            (1, "example.org"),
            (2, "sub.example.org"),
            (3, "sub.example.org"),
        ] {
            loc.zones.push(Located {
                client: cf::Client::new("mock").unwrap(),
                credential_id: id,
                credential_name: String::new(),
                zone_id: String::new(),
                zone: name.into(),
            });
        }
        assert_eq!(
            loc.find("app.sub.example.org")
                .unwrap()
                .unwrap()
                .credential_id,
            2
        );
    }
}
