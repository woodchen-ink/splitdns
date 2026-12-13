use super::*;

#[derive(Debug)]
pub(super) struct Confirmation(String);
impl std::fmt::Display for Confirmation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "需要确认: {}", self.0)
    }
}
impl std::error::Error for Confirmation {}
pub(super) fn confirm(approved: bool, header: String, lines: Vec<String>) -> Result<()> {
    if !approved {
        let mut msg = header;
        if !lines.is_empty() {
            msg.push_str("\n  ");
            msg.push_str(&lines.join("\n  "));
        }
        return Err(Confirmation(msg).into());
    }
    Ok(())
}
// 这里改的是线上解析, 每次执行都要能事后查到做了什么。
pub(super) fn apply(app: &App, id: i64, req: &Request) -> Result<String> {
    let result = run(app, id, req);
    let (plan, step) = (id, req.step_id);
    match &result {
        Ok(msg) => tracing::info!(plan, step, msg, "步骤已执行"),
        Err(e) if e.is::<Confirmation>() => {}
        Err(e) => tracing::error!(plan, step, err = format!("{e:#}"), "步骤执行失败"),
    }
    result
}
fn run(app: &App, id: i64, req: &Request) -> Result<String> {
    let (p, h) = {
        let conn = app.db.lock();
        let p = db::plan(&conn, id)?;
        let h = db::hostname(&conn, p.hostname_id)?;
        (p, h)
    };
    let step = p
        .steps
        .iter()
        .find(|s| s.id == req.step_id)
        .with_context(|| format!("流程 {id} 下没有步骤 {}", req.step_id))?;
    let key = step.key.as_str();
    // Reject stale steps after changing from delegation to direct hosting.
    ensure!(
        plan::build(&h, p.kind == "teardown")
            .iter()
            .any(|s| s.key == key),
        "该步骤已不适用于当前配置, 请刷新流程"
    );
    if key.starts_with("teardown.") {
        return teardown::execute(app, &h, key, req.confirm);
    }
    let s = inspect(app, &h).snapshot;
    let z = zone(&h);
    match key {
        "saas.fallback_origin" => {
            let o = fallback(&h)
                .context("这个域名没有绑定「SaaS 回退源」类型的回源, 先去回源配置里加一个")?;
            let (c, z) = saas(app, &h)?;
            let mut actions = vec![];
            let msg = ensure_origin_record(&c, &z, &h.saas_zone, &o)?;
            if !msg.is_empty() {
                actions.push(msg)
            }
            if !same(&s.fallback_origin, &o.value) {
                c.set_fallback_origin(&z, &o.value)?;
                actions.push(format!("已把回退源设为 {}", o.value))
            }
            if actions.is_empty() {
                return Ok("回退源已经是期望值, 无需改动".into());
            }
            Ok(actions.join("; ") + "。回退源状态转为有效通常要一分钟左右")
        }
        "saas.custom_hostname" => {
            let (c, z) = saas(app, &h)?;
            let o = custom(&h).unwrap_or_default();
            let origin = &o.value;
            let sni = if o.sni.is_empty() { origin } else { &o.sni };
            if let Some(existing) = c.find_custom_hostname(&z, &h.hostname)? {
                if same(&existing.custom_origin_server, origin) {
                    return Ok("自定义主机名已存在且源服务器正确, 无需改动".into());
                }
                c.update_custom_origin(&z, &existing.id, origin, sni)?;
                return Ok(if origin.is_empty() {
                    "已把源服务器改回默认回退源".into()
                } else {
                    format!("已把源服务器改成 {origin} (SNI {sni}), 记得那台机器上要有这个 SNI 的 router")
                });
            }
            let ch = c.create_custom_hostname(&z, &h.hostname, origin, sni)?;
            let mut msg = format!(
                "已创建自定义主机名 {} (TXT 验证, 最低 TLS 1.2)",
                ch.hostname
            );
            if !origin.is_empty() {
                msg += &format!(
                    "; 源服务器 {origin}, 记得在那台机器上给这个 SNI 挂一个 router, 否则回源 403"
                )
            }
            Ok(msg + "。刷新后就能看到要写的验证 TXT")
        }
        "dnspod.zone" => add_zone(app, &h),
        "dnspod.dcv_txt" => {
            let missing = missing_txt(&h, &s);
            if missing.is_empty() {
                return Ok("验证 TXT 已经齐了, 无需改动".into());
            }
            let c = dnspod_client(app, h.dnspod_credential_id)?;
            for t in &missing {
                c.create_record(
                    z,
                    dp::NewRecord {
                        sub_domain: relative(&t.name, z),
                        kind: "TXT".into(),
                        line: "默认".into(),
                        value: t.value.clone(),
                        ..Default::default()
                    },
                )?;
            }
            Ok(format!(
                "已写入 {} 条验证 TXT, 等 CF 轮询到就会签发证书",
                missing.len()
            ))
        }
        "dnspod.routes" => routes(app, &h, &s, req.confirm),
        "cf.delegation" => {
            ensure!(
                !s.dnspod_nameservers.is_empty(),
                "还没拿到 DNSPod 分配的 NS, 先完成添加域名那一步"
            );
            let (c, z) = parent(app, &h)?;
            let mut created = vec![];
            for ns in &s.dnspod_nameservers {
                if s.delegation.iter().any(|n| same(n, ns)) {
                    continue;
                }
                c.create_record(
                    &z,
                    cf::NewRecord {
                        kind: "NS".into(),
                        name: h.hostname.clone(),
                        content: ns.clone(),
                        comment: "splitdns 委派".into(),
                        ..Default::default()
                    },
                )?;
                created.push(ns.as_str());
            }
            Ok(if created.is_empty() {
                "委派记录已经齐了, 无需改动".into()
            } else {
                format!(
                    "已加委派 NS: {}。父区其它记录没有任何改动",
                    created.join(", ")
                )
            })
        }
        "cf.cleanup" => cleanup(app, &h, req.confirm, req.action == "migrate"),
        "saas.cert" => bail!("这一步只需要等待, CF 会自己签发证书"),
        _ => bail!("步骤 {key} 只能手动完成"),
    }
}
fn add_zone(app: &App, h: &Hostname) -> Result<String> {
    let dp = dnspod_client(app, h.dnspod_credential_id)?;
    let z = zone(h);
    if let Err(e) = dp.create_domain(z) {
        if !dp::needs_ownership_txt(&e) {
            return Err(e);
        }
        ensure!(delegated(h),"DNSPod 要求先验证 {z} 的归属 (通常是它已被别的账号添加)。请到当前能改这个域名解析的地方按 DNSPod 提示加验证 TXT, 或在 DNSPod 控制台完成找回, 再回来重试");
        let t = dp.subdomain_ownership_txt(z)?;
        let c = cloudflare_client(app, h.cf_credential_id).context("要把验证 TXT 写进父区")?;
        let id = c.zone_id_by_name(&t.domain).with_context(|| {
            format!(
                "DNSPod 要求把验证 TXT 加在 {} 上, 但这份凭据看不到这个 zone",
                t.domain
            )
        })?;
        if !c
            .list_records(&id, &t.fqdn, "TXT")?
            .iter()
            .any(|r| r.content.trim_matches('"') == t.value)
        {
            c.create_record(
                &id,
                cf::NewRecord {
                    kind: "TXT".into(),
                    name: t.fqdn.clone(),
                    content: t.value.clone(),
                    comment: "splitdns: DNSPod 域名归属验证".into(),
                    ..Default::default()
                },
            )
            .with_context(|| format!("在 {} 写验证 TXT 失败", t.domain))?;
        }
        if dp.create_domain(z).is_err() {
            return Ok(format!(
                "已把归属验证 TXT {} = {} 写进 {}, 但 DNSPod 还没读到。等一两分钟再点一次这一步。",
                t.fqdn, t.value, t.domain
            ));
        }
        dp.enable_domain(z)?;
        return Ok(format!(
            "已通过归属验证 (TXT 写在 {}), 添加域名 {z} 并启用解析",
            t.domain
        ));
    }
    dp.enable_domain(z)?;
    let mut msg = format!("已添加域名 {z} 并启用解析");
    if let Ok(d) = dp.describe_domain(z) {
        msg += &format!(", 分配到的 NS: {}", d.nameservers.join(", "))
    }
    Ok(msg)
}
fn routes(app: &App, h: &Hostname, s: &Snapshot, approved: bool) -> Result<String> {
    let dp = dnspod_client(app, h.dnspod_credential_id)?;
    let z = zone(h);
    let name = route_name(h);
    let live = dp.list_records(z)?;
    let records: Vec<_> = live.iter().map(Record::from).collect();
    let mut plans = vec![];
    for r in &h.routes {
        let values = expected(r, s).with_context(|| format!("线路 {}", r.line))?;
        plans.push(plan_line(&records, &name, &r.line, values)?);
    }
    let mut created = vec![];
    let mut pending = vec![];
    let mut create = |p: &LinePlan, w: &Want| -> Result<()> {
        dp.create_record(z, w.new_record(&name, &p.line, 0))?;
        created.push(format!("{} → {}", p.line, w.describe()));
        Ok(())
    };
    for p in &plans {
        let l = &p.line;
        for &i in &p.delete {
            pending.push(format!("线路「{l}」: 删除 {}", records[i].describe()))
        }
        for (i, w) in &p.modify {
            pending.push(format!(
                "线路「{l}」: {} → {}",
                records[*i].describe(),
                w.describe()
            ))
        }
        for w in &p.create {
            if p.reshapes(&records) {
                pending.push(format!("线路「{l}」: 新增 {}", w.describe()))
            } else {
                create(p, w)?
            }
        }
    }
    if !pending.is_empty() && !approved {
        let mut header =
            "以下线路已有记录且与配置不符, 确认后按清单覆盖 / 删除 (旧值会丢)".to_string();
        let count = plans
            .iter()
            .filter(|p| !p.reshapes(&records))
            .map(|p| p.create.len())
            .sum::<usize>();
        if count > 0 {
            header = format!("缺失的 {count} 条已先补上。{header}")
        }
        confirm(approved, header, pending)?;
    }
    let mut changed = vec![];
    for p in &plans {
        for &i in &p.delete {
            dp.delete_record(z, live[i].id)?;
            changed.push(format!("{}: 删除 {}", p.line, records[i].describe()))
        }
        for (i, w) in &p.modify {
            let r = &live[*i];
            dp.modify_record(z, r.id, w.new_record(&name, &p.line, r.ttl))?;
            changed.push(format!(
                "{}: {} → {}",
                p.line,
                records[*i].describe(),
                w.describe()
            ))
        }
        if p.reshapes(&records) {
            for w in &p.create {
                create(p, w)?
            }
        }
    }
    let mut msg = vec![];
    if !created.is_empty() {
        msg.push(format!("已创建: {}", created.join("; ")))
    }
    if !changed.is_empty() {
        msg.push(format!("已覆盖: {}", changed.join("; ")))
    }
    Ok(if msg.is_empty() {
        "线路记录已经齐了, 无需改动".into()
    } else {
        msg.join("。")
    })
}

fn migration(
    h: &Hostname,
    records: &[cf::DnsRecord],
    existing: &[dp::Record],
) -> (Vec<String>, Vec<dp::NewRecord>) {
    let z = zone(h);
    let mut lines = vec![];
    let mut moves = vec![];
    for r in records {
        let sub = relative(&r.name, z);
        let reason = if sub == "@" {
            "这条就是接入域名本身, 落点归线路配置管, 旧值直接删掉".into()
        } else if sub.starts_with("_acme-challenge") || sub.starts_with("_cf-custom-hostname") {
            "验证记录由流程自己维护, 不用搬".into()
        } else if !matches!(
            r.kind.as_str(),
            "A" | "AAAA" | "CNAME" | "TXT" | "MX" | "SRV" | "CAA"
        ) {
            format!("{} 记录属于区本身的元数据, 不搬", r.kind)
        } else if existing
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(&sub) && e.kind == r.kind)
        {
            "DNSPod 上已有同名同类型记录".into()
        } else {
            String::new()
        };
        if !reason.is_empty() {
            lines.push(format!("跳过  {} {} —— {reason}", r.name, r.kind));
            continue;
        }
        lines.push(format!(
            "搬走  {} {} {} → {z} 的 {sub}",
            r.name, r.kind, r.content
        ));
        if r.proxied {
            lines.push("      ⚠ 这条原本是橙云(经过 CF 代理), 搬到 DNSPod 后就是直连了".into())
        }
        moves.push(dp::NewRecord {
            sub_domain: sub,
            kind: r.kind.clone(),
            line: "默认".into(),
            value: r.content.clone(),
            ttl: r.ttl.max(dp::DEFAULT_TTL as i64) as u64,
            priority: r.priority.map(|n| n as u64),
        });
    }
    (lines, moves)
}
fn cleanup(app: &App, h: &Hostname, approved: bool, migrate: bool) -> Result<String> {
    let (c, id) = parent(app, h)?;
    let rs = c.shadowed_records(&id, &h.hostname)?;
    if rs.is_empty() {
        return Ok("父区没有被遮蔽的记录, 无需清理".into());
    }
    let mut prefix = String::new();
    if migrate {
        let dp = dnspod_client(app, h.dnspod_credential_id)?;
        let z = zone(h);
        let (lines, moves) = migration(h, &rs, &dp.list_records(z)?);
        confirm(
            approved,
            format!(
                "将按下面的方式处理 {} 里这 {} 条被遮蔽的记录, 搬完即从父区删除",
                h.parent_zone,
                rs.len()
            ),
            lines,
        )?;
        prefix = format!("已搬 {} 条到 {z}, ", moves.len());
        for (i, r) in moves.into_iter().enumerate() {
            let name = r.sub_domain.clone();
            dp.create_record(z, r).with_context(|| {
                format!("搬 {name} 到 DNSPod 失败 (已搬 {i} 条, 父区未做任何删除)")
            })?;
        }
    } else {
        confirm(approved,format!("将从 {} 直接删除以下 {} 条记录\n  {}\n\n其中如果有还在服务的记录, 请改用「先迁移到 DNSPod 再删」",h.parent_zone,rs.len(),rs.iter().map(describe_cf).collect::<Vec<_>>().join("\n  ")),vec![])?;
    }
    for r in &rs {
        c.delete_record(&id, &r.id)?;
    }
    Ok(format!("{prefix}已从父区删除 {} 条被遮蔽的记录", rs.len()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmation_preserves_itemized_scope() {
        let lines = vec!["a".into(), "b".into()];
        let e = confirm(false, "header".into(), lines.clone()).unwrap_err();
        assert!(e.is::<Confirmation>());
        assert_eq!(e.to_string(), "需要确认: header\n  a\n  b");
        assert!(confirm(true, "header".into(), lines).is_ok());
    }
    #[test]
    fn migrate_filters_managed_and_existing_records_preserves_mx() {
        let h = Hostname {
            hostname: "img.example.com".into(),
            parent_zone: "example.com".into(),
            ..Default::default()
        };
        let rr = |name: &str, k: &str| cf::DnsRecord {
            name: name.into(),
            kind: k.into(),
            ttl: 1,
            priority: Some(10),
            ..Default::default()
        };
        let rs = [
            rr("img.example.com", "A"),
            rr("_acme-challenge.img.example.com", "TXT"),
            rr("old.img.example.com", "A"),
            rr("mx.img.example.com", "MX"),
            rr("child.img.example.com", "NS"),
        ];
        let existing = [dp::Record {
            name: "old".into(),
            kind: "A".into(),
            ..Default::default()
        }];
        let (lines, moves) = migration(&h, &rs, &existing);
        assert_eq!(lines.len(), 5);
        assert_eq!(moves.len(), 1);
        let r = &moves[0];
        assert_eq!(r.sub_domain, "mx");
        assert_eq!(r.ttl, 600);
        assert_eq!(r.priority, Some(10));
    }
}
