use super::*;

pub(super) fn missing_txt<'a>(h: &Hostname, s: &'a Snapshot) -> Vec<&'a Txt> {
    let ch = &s.custom_hostname;
    std::iter::once(&ch.ownership_txt)
        .chain(&ch.dcv_txt)
        .filter(|req| {
            !req.name.is_empty()
                && !s.records.iter().any(|r| {
                    r.kind == "TXT"
                        && same(&r.name, &relative(&req.name, zone(h)))
                        && r.value.trim_matches('"') == req.value.trim_matches('"')
                })
        })
        .collect()
}
impl Record {
    pub fn describe(&self) -> String {
        format!("{} {}", self.kind.to_uppercase(), self.value)
    }
}
fn wants(ws: &[Want]) -> String {
    ws.iter()
        .map(Want::describe)
        .collect::<Vec<_>>()
        .join(" + ")
}
fn sorted(xs: &[String]) -> Vec<String> {
    let mut ns: Vec<_> = xs.iter().map(|v| normalize(v)).collect();
    ns.sort();
    ns
}

pub(super) fn evaluate(h: &Hostname, s: &Snapshot) -> Vec<Finding> {
    let mut out = vec![];
    if delegated(h) {
        let got = sorted(&s.delegation);
        let want = sorted(&s.dnspod_nameservers);
        if got.is_empty() {
            out.push(finding(
                "error",
                "delegation.missing",
                "父区没有 NS 委派记录",
                "",
                "在 CF 父区给该子域名加 NS 记录, 指向 DNSPod 分配的那组 NS",
            ));
        } else if !want.is_empty() && got != want {
            out.push(finding(
                "error",
                "delegation.mismatch",
                "委派的 NS 与 DNSPod 分配的不一致",
                format!("父区: {} / DNSPod: {}", got.join(", "), want.join(", ")),
                "以 DNSPod 控制台显示的 NS 为准, 改掉父区的 NS 记录",
            ));
        }
        if !s.shadowed_records.is_empty() {
            out.push(finding(
                "warn",
                "shadowed.records",
                format!("父区有 {} 条记录被委派遮蔽", s.shadowed_records.len()),
                s.shadowed_records.join("; "),
                "这些记录不生效但会误导排查, 建议从 CF 父区删掉",
            ));
        }
    } else if s.dnspod_dns_status.eq_ignore_ascii_case("DNS_ERROR") {
        out.push(finding(
            "warn",
            "dnspod.ns_unpointed",
            "DNSPod 检测到域名的 NS 没有指向它",
            format!(
                "{} 的 DNS 检测状态是 DNS_ERROR, NS 不对时记录配得再对也不生效",
                zone(h)
            ),
            format!(
                "到域名注册商处把 NS 改成 DNSPod 分配的那组 ({})。刚改过的话等 DNSPod 重新检测即可",
                s.dnspod_nameservers.join(", ")
            ),
        ));
    }
    if !h.saas_zone.is_empty() {
        saas_checks(h, s, &mut out);
    }
    let name = route_name(h);
    for r in &h.routes {
        let values = match expected(r, s) {
            Ok(v) => v,
            Err(e) => {
                out.push(finding(
                    "error",
                    "route.origin_unresolved",
                    format!("线路「{}」的回源无法解析", r.line),
                    e.to_string(),
                    "检查该线路绑定的回源配置",
                ));
                continue;
            }
        };
        let p = match plan_line(&s.records, &name, &r.line, values) {
            Ok(p) => p,
            Err(e) => {
                out.push(finding(
                    "error",
                    "route.ambiguous",
                    e.to_string(),
                    "",
                    format!(
                        "到 DNSPod 的 {} 里把主机记录 {} 在这条线路上的同类型记录删到只剩一条",
                        zone(h),
                        name
                    ),
                ));
                continue;
            }
        };
        if p.existing.is_empty() {
            out.push(finding("error","route.missing",format!("线路「{}」在 DNSPod 上没有记录",p.line),format!("期望 {}",wants(&p.want)),format!("在 DNSPod 的 {} 里给主机记录 {} 加「{}」线路记录, 或在「配置分线路解析记录」那一步点自动执行",zone(h),name,p.line)));
            continue;
        }
        if !p.create.is_empty() {
            out.push(finding(
                "error",
                "route.missing",
                format!(
                    "线路「{}」还缺 {} 记录",
                    p.line,
                    p.create
                        .iter()
                        .map(|w| w.kind)
                        .collect::<Vec<_>>()
                        .join(" / ")
                ),
                format!("期望补上 {}", wants(&p.create)),
                "在「配置分线路解析记录」那一步点自动执行, 补缺失的记录不会动现有解析",
            ));
        }
        for (i, w) in &p.modify {
            let rec = &s.records[*i];
            out.push(finding("error","route.mismatch",format!("线路「{}」指向的目标与配置不符",p.line),format!("实际 {} / 期望 {}",rec.describe(),w.describe()),"在「配置分线路解析记录」那一步让程序覆盖 (会先列出差异等确认), 或把这里的回源配置改成实际值"));
        }
        for i in &p.delete {
            let rec = &s.records[*i];
            out.push(finding("error","route.extra",format!("线路「{}」多出一条配置里没有的 {} 记录",p.line,rec.kind.to_uppercase()),format!("实际 {}",rec.describe()),"在「配置分线路解析记录」那一步让程序清掉 (会先列出清单等确认), 或把这个地址补进落点配置"));
        }
        for i in &p.existing {
            let rec = &s.records[*i];
            if !rec.enabled {
                out.push(finding(
                    "error",
                    "route.disabled",
                    format!(
                        "线路「{}」的 {} 记录处于停用状态",
                        p.line,
                        rec.kind.to_uppercase()
                    ),
                    "",
                    "在 DNSPod 里启用该记录",
                ));
            }
        }
    }
    if !h.routes.is_empty() && !h.routes.iter().any(|r| r.line == "默认") {
        out.push(finding(
            "warn",
            "route.no_default",
            "没有配置兜底的「默认」线路",
            "",
            "把覆盖面最广的那条线路改挂到「默认」, 否则识别不出归属的解析器拿不到记录",
        ));
    }
    let mut others = BTreeMap::<&str, Vec<String>>::new();
    for rec in &s.records {
        if same(&rec.name, &name)
            && is_target(&rec.kind)
            && !h.routes.iter().any(|r| r.line == rec.line)
        {
            others.entry(&rec.line).or_default().push(rec.describe());
        }
    }
    for (line, actual) in others {
        out.push(finding(
            "warn",
            "route.undeclared",
            format!("DNSPod 上的线路「{}」没有在这里登记", line),
            format!("实际指向 {}", actual.join(" + ")),
            "补一条线路配置, 或确认这条解析是否该删",
        ));
    }
    if !s.dnspod_nameservers.is_empty() && !s.dnspod_enabled {
        out.push(finding(
            "error",
            "dnspod.paused",
            "DNSPod 上这个域名的解析没有对外生效",
            format!("DNSPod 返回的状态是 {}", shown(&s.dnspod_status)),
            "记录配得再对也不会生效。在「在 DNSPod 添加域名」那一步点自动执行即可开启",
        ));
    }
    if s.dnspod_missing {
        out.push(finding(
            "error",
            "dnspod.missing",
            "DNSPod 上查不到这个域名",
            "",
            "在配置流程的「在 DNSPod 添加域名」那一步点自动执行",
        ));
    }
    out
}
fn saas_checks(h: &Hostname, s: &Snapshot, out: &mut Vec<Finding>) {
    if s.fallback_origin_status != "active" {
        out.push(finding(
            "error",
            "saas.fallback_inactive",
            "SaaS 区的回退源不是有效状态",
            format!(
                "回退源 {}, 状态 {}",
                shown(&s.fallback_origin),
                shown(&s.fallback_origin_status)
            ),
            "回退源必须是该区内一条橙云记录且状态有效, 否则这个区下所有自定义主机名都验证不过",
        ));
    }
    if let Some(want) = fallback(h).filter(|o| {
        !o.value.is_empty() && !s.fallback_origin.is_empty() && !same(&o.value, &s.fallback_origin)
    }) {
        out.push(finding(
            "error",
            "saas.fallback_mismatch",
            "SaaS 区的回退源与配置不符",
            format!("实际 {} / 配置 {}", s.fallback_origin, want.value),
            "在「在 SaaS 区设置回退源」那一步点自动执行, 程序会把它改过去",
        ));
    }
    let ch = &s.custom_hostname;
    if !ch.exists {
        out.push(finding(
            "error",
            "saas.custom_hostname_missing",
            "SaaS 区里没有这个自定义主机名",
            "",
            format!(
                "在 {} 区的自定义主机名页面添加 {}, 验证方式选 TXT",
                h.saas_zone, h.hostname
            ),
        ));
        return;
    }
    if ch.status != "active" {
        out.push(finding(
            "error",
            "saas.hostname_pending",
            "自定义主机名尚未通过验证",
            format!("当前状态 {}", shown(&ch.status)),
            "确认归属验证 TXT 已经写进权威 DNS 并已生效",
        ));
    }
    if ch.ssl_status != "active" {
        out.push(finding(
            "error",
            "saas.cert_pending",
            "证书还没签发或部署完成",
            format!("当前状态 {}", shown(&ch.ssl_status)),
            "确认 DCV 的 TXT 一条不少地写进了权威 DNS",
        ));
    }
    if ch.validation_method.eq_ignore_ascii_case("http") {
        out.push(finding(
            "warn",
            "saas.http_validation",
            "证书验证方式是 HTTP",
            "",
            "这个域名的权威 DNS 已经委派出去, HTTP 验证在切换期间容易卡住, 建议改成 TXT",
        ));
    }
    if matches!(ch.min_tls_version.as_str(), "1.0" | "1.1") {
        out.push(finding(
            "warn",
            "saas.min_tls",
            "最低 TLS 版本偏低",
            format!("当前 {}", ch.min_tls_version),
            "自定义主机名默认给的是 TLS 1.0, 建议手动调到 1.2",
        ));
    }
    let expiry = &ch.cert_expires_at;
    if let Ok(exp) = chrono::DateTime::parse_from_rfc3339(expiry)
        .or_else(|_| chrono::DateTime::parse_from_str(expiry, "%Y-%m-%d %H:%M:%S %z %Z"))
    {
        let left = exp.signed_duration_since(chrono::Utc::now());
        if left <= chrono::Duration::days(21) {
            let level = if left <= chrono::Duration::zero() {
                "error"
            } else {
                "warn"
            };
            out.push(finding(
                level,
                "saas.cert_expiring",
                "证书即将到期或已过期",
                format!("到期时间 {}, 剩余 {} 天", expiry, left.num_days()),
                "CF 正常会自动续期, 到这一步说明续期卡住了, 检查 DCV 记录是否还在",
            ));
        }
    }
    match custom(h) {
        None if !ch.custom_origin.is_empty() => {
            out.push(finding(
                "warn",
                "saas.custom_origin_undeclared",
                "CF 上配了自定义源服务器, 但这里没登记",
                format!("CF 实际值 {}", ch.custom_origin),
                "在线路里加一条「CF SaaS 自定义源」类型的落点登记它, 或者确认这个源是不是该去掉",
            ));
        }
        Some(want) if !same(&ch.custom_origin, &want.value) => {
            out.push(finding(
                "error",
                "saas.custom_origin_mismatch",
                "CF 上的自定义源服务器与配置不符",
                format!("CF 实际 {} / 配置 {}", shown(&ch.custom_origin), want.value),
                "在「添加自定义主机名」那一步点自动执行, 程序会把它改过去",
            ));
        }
        Some(want) => {
            let sni = if want.sni.is_empty() {
                want.value
            } else {
                want.sni
            };
            out.push(finding("warn","saas.custom_origin_sni","使用了自定义源服务器, 源站必须能路由这个 SNI",format!("源服务器 {}, SNI {}",ch.custom_origin,shown(&ch.custom_origin_sni)),format!("在那台机器上给 {} 挂一个 router/vhost, 指向哪个服务、有没有证书都无所谓; 缺了会直接回源 403。这一项程序无法自动验证",sni)));
        }
        _ => {}
    }
    let rec = &ch.custom_origin_record;
    if rec.checked {
        if !rec.found {
            out.push(finding("error","saas.custom_origin_record_missing","自定义源服务器没有对应的解析记录",format!("CF 上查不到 {} 的任何记录",ch.custom_origin),"CF 要求自定义源服务器是本账号 DNS 里的一条橙云记录。到「回源」页面给它填上源站 IP 再点「建解析」, 或者自己在 CF 建一条指向源站的橙云记录"));
        } else if !rec.proxied {
            out.push(finding(
                "error",
                "saas.custom_origin_record_grey",
                "自定义源服务器那条记录是灰云的",
                format!("{} {} → {}", rec.kind, ch.custom_origin, rec.content),
                "在 CF 里给这条记录打开代理。灰云时 CF 不会把流量转过去, 回源直接失败",
            ));
        }
    }
    let missing = missing_txt(h, s);
    if !missing.is_empty() {
        let lines = missing
            .iter()
            .map(|t| format!("{} = {}", relative(&t.name, zone(h)), t.value))
            .collect::<Vec<_>>();
        out.push(finding(
            "error",
            "dcv.incomplete",
            format!("还缺 {} 条 CF 要求的验证 TXT", missing.len()),
            lines.join("; "),
            format!("到 DNSPod 的 {} 里按「默认」线路补齐这些 TXT", zone(h)),
        ));
    }
}
