use super::*;
use rusqlite::{params, OptionalExtension};
pub(super) fn build(h: &Hostname, teardown: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut add = |key: &str,
                   title: &str,
                   instruction: String,
                   eta_seconds: i64,
                   mode: &str,
                   verifiable: bool| {
        steps.push(Step {
            seq: steps.len() as i64 + 1,
            key: key.into(),
            title: title.into(),
            instruction,
            mode: mode.into(),
            status: "pending".into(),
            eta_seconds,
            verifiable,
            ..Default::default()
        });
    };
    if !teardown {
        if !h.saas_zone.is_empty() {
            add("saas.fallback_origin","在 SaaS 区设置回退源",format!("到 CF 的 {} 区 → SSL/TLS → 自定义主机名, 先启用 Cloudflare for SaaS。\n在该区建一条橙云(Proxied)记录指向你的源站, 再把这个主机名填进「回退源」。\n回退源状态不是「有效」时, 后面的自定义主机名验证不会通过。",h.saas_zone),60,"manual",true);
        }
        if !h.saas_zone.is_empty() {
            add("saas.custom_hostname","添加自定义主机名",format!("在同一页面点「添加自定义主机名」, 填 {}。\n证书验证方式必须选 TXT —— HTTP 验证要求域名已经指向 CF 才能过, 而这时解析还没切过来, 会卡死。",h.hostname),30,"manual",true);
        }
        if delegated(h) {
            add("dnspod.zone","在 DNSPod 添加域名",format!("到 DNSPod「添加域名」处直接填 {} (子域名可以当独立域名添加, 免费版即可)。\n添加后进域名详情, 记下它分配给你的那组 NS —— 后面委派要用, 以控制台显示的为准。",zone(h)),30,"manual",true);
        }
        if !delegated(h) {
            add("dnspod.zone","确认域名在 DNSPod 上且解析已启用",format!("确认 {} 已经加进这个腾讯云账号的 DNSPod 并处于启用状态。\n这个域名的解析本来就在 DNSPod 上, 不需要任何委派操作。",zone(h)),30,"manual",true);
        }
        if !h.saas_zone.is_empty() {
            add("dnspod.dcv_txt","写入 CF 要求的验证 TXT","等这一步刷新出具体记录值后再操作。CF 的 DCV 记录在证书带通配符 SAN 时会有多条同名不同值, 必须全部写进去, 少一条证书就签不出来。".into(),300,"manual",true);
        }
        add("dnspod.routes","配置分线路解析记录","等这一步刷新出具体记录值后再操作。TTL 用 600 秒 —— DNSPod 免费版最低就是它, 填更小会被拒。".into(),300,"manual",true);
        if delegated(h) {
            add("cf.cleanup","清空父区里该子域名的旧记录",format!("到 CF 的 {} 区, 删掉 {} 以及它下面所有已有记录。\n留着不会报错, 但委派之后它们会变成 shadowed records —— 列表里看得见, 实际一条都不生效。",h.parent_zone,h.hostname),30,"manual",true);
        }
        if delegated(h) {
            add("cf.delegation","在父区加 NS 委派",format!("在 CF 的 {} 区加 NS 记录, 名称填 {}, 内容填 DNSPod 分配的那组 NS (通常两条)。\n代理状态显示「仅 DNS」是正常的, NS 类型没有橙云开关。\n这一步只影响这一个名字, 父区其它记录和注册商那边都不用动。",h.parent_zone,relative(&h.hostname,&h.parent_zone)),600,"manual",true);
        }
        if !h.saas_zone.is_empty() {
            add("saas.cert","等待证书签发并部署","不需要操作。CF 会在验证记录生效后自动签发并部署证书, 主机名状态和证书状态都变成「有效」即完成。".into(),600,"wait",true);
        }
        if h.routes
            .iter()
            .filter_map(target)
            .any(|o| o.needs_sni_route())
        {
            add("origin.sni_route","在源站上补 SNI 对应的路由","这个域名用了自定义源服务器。CF 回源时 Host 头是访问域名, 但 TLS 握手的 SNI 是你填的那个源服务器名字, 源站上的 Traefik / Nginx 匹配不到对应 router 就会直接返回 403。\n在源站上给这个 SNI 名字随便挂一个 router / vhost 即可, 指向哪个服务、有没有证书都无所谓。\n这一步程序无法自动验证, 做完请手动确认。".into(),60,"manual",false);
        }
    } else {
        if delegated(h) {
            add("teardown.cf_delegation","撤掉父区里的 NS 委派",format!("到 CF 的 {} 区, 删掉名称为 {} 的 NS 记录。\n这一步一做完 {} 就不再解析了, 后面几步只是把各平台上的残留清干净。\n先撤委派再动 DNSPod: 反过来的话委派还指着已经不托管这个域名的 NS, 解析器拿到的是 SERVFAIL 并且会一直重试, 比干脆查不到更糟。",h.parent_zone,relative(&h.hostname,&h.parent_zone),h.hostname),600,"manual",true);
        }
        add(
            "teardown.dnspod_records",
            "删掉 DNSPod 上由本工具维护的解析记录",
            if delegated(h) {
                "等这一步刷新出具体清单后再操作。只删线路落点记录和证书验证 TXT, 其它记录一条不动 —— 那些可能是当初从父区搬过来的, 还在服务。".into()
            } else {
                format!("等这一步刷新出具体清单后再操作。这一步一做完 {} 就不再按分线路解析了 —— 直托模式没有委派, 删线路记录本身就是停止解析的那一刀。\n只删本工具维护的线路落点记录和证书验证 TXT, 域名下其它解析一条不动。",h.hostname)
            },
            60,
            "manual",
            true,
        );
        if delegated(h) {
            add("teardown.dnspod_zone","从 DNSPod 删掉这个域名",format!("到 DNSPod 把域名 {} 整个删掉。域名下如果还有别的记录会跟着一起没, 执行前的清单里会逐条列出来。\n想留着这个域名自己接着用的话, 跳过这一步。",zone(h)),30,"manual",true);
        }
        if !h.saas_zone.is_empty() {
            add("teardown.saas_custom_hostname","删掉 SaaS 区的自定义主机名",format!("到 CF 的 {} 区 → SSL/TLS → 自定义主机名, 删掉 {}。CF 会把它的证书一并吊销。\n本工具当初为它建的那条落点记录会一并清掉; 但区里还有别的自定义主机名指着同一个源服务器、或者它就是该区的回退源时不动 —— 删了会连累别人。",h.saas_zone,h.hostname),30,"manual",true);
        }
        if !h.saas_zone.is_empty() {
            add("teardown.saas_fallback","清掉 SaaS 区的回退源",format!("回退源是 {} 这个区共享的设置, 区里只要还有别的自定义主机名就绝对不能动 —— 删了它们会一起失效。\n程序会先数一遍, 只有确认区里已经没有别人才动手; 还有别人在用就跳过这一步。",h.saas_zone),30,"manual",true);
        }
        if delegated(h) {
            add("teardown.cf_leftovers","清掉父区里本工具写下的验证记录",format!("配置时如果做过 DNSPod 的域名归属验证, {} 里会留着一条 TXT。它现在没有任何作用, 但会一直躺在记录列表里误导排查。\n当初 DNSPod 要求把 TXT 加在别的主域名上的话, 那一条得自己去对应的区删 —— 这里只清父区。",h.parent_zone),30,"manual",true);
        }
    }
    steps
}
pub(super) fn create(app: &App, host: i64, kind: &str) -> Result<i64> {
    let kind = if kind.is_empty() { "setup" } else { kind };
    ensure!(
        matches!(kind, "setup" | "teardown"),
        "未知的流程类型 {kind:?}"
    );
    let mut conn = app.db.lock();
    let tx = conn.transaction()?;
    let h = db::hostname(&tx, host)?;
    let steps = build(&h, kind == "teardown");
    let existing=tx.query_row("SELECT id FROM plan WHERE hostname_id=?1 AND (kind=?2 OR (kind='' AND ?2='setup')) ORDER BY id DESC LIMIT 1",params![host,kind],|r|r.get::<_,i64>(0)).optional()?;
    let id = if let Some(id) = existing {
        id
    } else {
        tx.execute("INSERT INTO plan(created_at,updated_at,hostname_id,kind,status) VALUES(?1,?1,?2,?3,'running')",params![now(app),host,kind])?;
        tx.last_insert_rowid()
    };
    let old = db::plan(&tx, id)?;
    for s in &steps {
        // Step IDs, user overrides and verification timestamps survive template changes.
        if let Some(prev) = old.steps.iter().find(|o| o.key == s.key) {
            tx.execute("UPDATE step SET seq=?,title=?,instruction=?,mode=?,eta_seconds=?,verifiable=? WHERE id=?",params![s.seq,s.title,s.instruction,s.mode,s.eta_seconds,s.verifiable,prev.id])?;
        } else {
            tx.execute("INSERT INTO step(plan_id,seq,key,title,instruction,mode,eta_seconds,verifiable,status,last_error) VALUES(?,?,?,?,?,?,?,?,'pending','')",params![id,s.seq,s.key,s.title,s.instruction,s.mode,s.eta_seconds,s.verifiable])?;
        }
    }
    for o in &old.steps {
        if !steps.iter().any(|s| s.key == o.key) {
            tx.execute("DELETE FROM step WHERE id=?", [o.id])?;
        }
    }
    tx.commit()?;
    Ok(id)
}
pub(super) fn mark(app: &App, id: i64, req: &Request) -> Result<()> {
    let set = match req.action.as_str() {
        "done" => "status='done',done_at=?3,last_error=''",
        "started" => "status='waiting',started_at=?3",
        "skip" => "status='skipped',last_error=''",
        "reset" => "status='pending',last_error='',started_at=NULL,done_at=NULL",
        _ => bail!("未知操作"),
    };
    let sql = format!("UPDATE step SET {set} WHERE plan_id=?1 AND id=?2");
    let conn = app.db.lock();
    let count = if set.contains("?3") {
        conn.execute(&sql, params![id, req.step_id, now(app)])?
    } else {
        conn.execute(&sql, params![id, req.step_id])?
    };
    ensure!(count == 1, "流程 {id} 下没有步骤 {}", req.step_id);
    Ok(())
}
pub(super) fn refresh(app: &App, id: i64) -> Result<Value> {
    let h = {
        let conn = app.db.lock();
        db::hostname(&conn, db::plan(&conn, id)?.hostname_id)?
    };
    let report = inspect(app, &h);
    let ts = now(app);
    let mut conn = app.db.lock();
    let tx = conn.transaction()?;
    let mut p = db::plan(&tx, id)?;
    let mut done = true;
    for step in &mut p.steps {
        if step.status == "skipped" {
            continue;
        }
        instruction(step, &h, &report.snapshot);
        if !step.verifiable {
            done &= step.status == "done";
            continue;
        }
        step.last_checked_at = Some(ts.clone());
        match verify(&step.key, &h, &report) {
            None => {
                step.verifiable = false;
                step.last_error = "该步骤没有对应的自动验证规则, 请手动确认".into();
                done = false
            }
            Some(reason) if reason.is_empty() => {
                if step.status != "done" {
                    step.status = "done".into();
                    step.done_at = Some(ts.clone());
                }
                step.last_error.clear()
            }
            Some(reason) => {
                step.status = "waiting".into();
                step.done_at = None;
                step.last_error = reason;
                done = false
            }
        }
        tx.execute("UPDATE step SET instruction=?,verifiable=?,last_checked_at=?,last_error=?,status=?,done_at=? WHERE id=?",params![step.instruction,step.verifiable,ts,step.last_error,step.status,step.done_at,step.id])?;
    }
    if done && p.status != "done" {
        tx.execute(
            "UPDATE plan SET status='done',updated_at=? WHERE id=?",
            params![ts, id],
        )?;
        p.status = "done".into();
        p.updated_at = ts;
    }
    tx.commit()?;
    Ok(json!({"plan":p,"hostname":h,"report":report}))
}
fn verify(key: &str, h: &Hostname, report: &Report) -> Option<String> {
    let s = &report.snapshot;
    let ch = &s.custom_hostname;
    let reasons = |prefix: &str| {
        report
            .findings
            .iter()
            .filter(|f| f.level == "error" && f.code.starts_with(prefix))
            .map(|f| {
                if f.detail.is_empty() {
                    f.title.clone()
                } else {
                    format!("{}: {}", f.title, f.detail)
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let dep = match key {
        "teardown.cf_delegation" => "parent",
        "teardown.dnspod_records" | "teardown.dnspod_zone" => "dnspod",
        "teardown.saas_custom_hostname" | "teardown.saas_fallback" => "saas",
        "teardown.cf_leftovers" => "leftovers",
        _ => "",
    };
    if let Some(e) = s.fetch_errors.get(dep).or_else(|| {
        if dep == "leftovers" {
            s.fetch_errors.get("parent")
        } else {
            None
        }
    }) {
        return Some(format!("这轮没能读到实际状态, 无法确认是否清干净: {e}"));
    }
    let mut reason = String::new();
    match key {
        "saas.fallback_origin" => {
            if s.fallback_origin_status != "active" {
                reason = format!(
                    "回退源状态为 {:?}, 需要 active",
                    shown(&s.fallback_origin_status)
                )
            } else if let Some(o) =
                fallback(h).filter(|o| !o.value.is_empty() && !same(&o.value, &s.fallback_origin))
            {
                reason = format!("回退源还是 {}, 期望 {}", shown(&s.fallback_origin), o.value)
            }
        }
        "saas.custom_hostname" => {
            reason = if !ch.exists {
                "SaaS 区里还没有这个自定义主机名".into()
            } else {
                reasons("saas.custom_origin_mismatch")
            }
        }
        "dnspod.zone" => {
            if s.dnspod_nameservers.is_empty() {
                reason = "DNSPod 上还查不到这个域名".into()
            } else if !s.dnspod_enabled {
                reason = format!(
                    "域名加好了, 但解析没有对外生效 (DNSPod 状态: {})",
                    shown(&s.dnspod_status)
                )
            }
        }
        "dnspod.dcv_txt" => {
            let n = missing_txt(h, s).len();
            if n > 0 {
                reason = format!("还缺 {n} 条验证 TXT")
            }
        }
        "dnspod.routes" => reason = reasons("route."),
        "cf.cleanup" => {
            if !s.shadowed_records.is_empty() {
                reason = format!("父区还有 {} 条记录被遮蔽", s.shadowed_records.len())
            }
        }
        "cf.delegation" => reason = reasons("delegation."),
        "saas.cert" => {
            if ch.status != "active" || ch.ssl_status != "active" {
                reason = format!(
                    "主机名状态 {:?} / 证书状态 {:?}",
                    shown(&ch.status),
                    shown(&ch.ssl_status)
                )
            }
        }
        "teardown.cf_delegation" => {
            if !s.delegation.is_empty() {
                reason = format!(
                    "父区还有 {} 条委派 NS: {}",
                    s.delegation.len(),
                    s.delegation.join(", ")
                )
            }
        }
        "teardown.dnspod_records" => {
            let n = s
                .records
                .iter()
                .filter(|r| managed(h, &r.name, &r.line, &r.kind))
                .count();
            if n > 0 {
                reason = format!("DNSPod 上还有 {n} 条本工具维护的记录")
            }
        }
        "teardown.dnspod_zone" => {
            if !s.dnspod_missing {
                reason = "DNSPod 上还查得到这个域名".into()
            }
        }
        "teardown.saas_custom_hostname" => {
            if ch.exists {
                reason = format!("SaaS 区里还有这个自定义主机名 (状态 {})", shown(&ch.status))
            }
        }
        "teardown.saas_fallback" => {
            if !s.fallback_origin.is_empty() {
                reason = format!("SaaS 区的回退源还是 {}", s.fallback_origin)
            }
        }
        "teardown.cf_leftovers" => {
            if !s.parent_leftovers.is_empty() {
                reason = format!("父区还有 {} 条本工具写下的记录", s.parent_leftovers.len())
            }
        }
        _ => return None,
    }
    Some(reason)
}
fn instruction(step: &mut Step, h: &Hostname, s: &Snapshot) {
    let z = zone(h);
    let host = &h.hostname;
    let parent = &h.parent_zone;
    let name = relative(host, parent);
    step.instruction=match step.key.as_str(){
 "dnspod.routes"=>{
 let mut msg=format!("到 DNSPod 的 {z} 里, 给主机记录 {} 按线路加记录:\n",route_name(h));
 for r in &h.routes{match expected(r,s){Ok(vs)=>for v in vs{msg+=&format!("  线路 {}   {}   值 {v}\n",r.line,record_type(&v))},Err(e)=>msg+=&format!("  线路 {}   ⚠ {e}\n",r.line)}}
 msg+"TTL 用 600 秒(DNSPod 免费版最低)。双栈的线路 A 和 AAAA 各一条。CF 那条务必挂在「默认」线兜底, 只配境内+境外会让识别不出归属的解析器拿不到记录。"
 }
 "dnspod.dcv_txt"=>{let missing=missing_txt(h,s);if missing.is_empty(){return}
 let mut msg=format!("到 DNSPod 的 {z} 里补这些 TXT 记录 (线路选「默认」):\n");
 for t in missing{msg+=&format!("  主机记录 {}   值 {}\n",relative(&t.name,z),t.value)}
 msg+"同名多条是正常的, 证书带通配符 SAN 时基础域名和通配符各要一条, 少一条证书就签不出来。"}
 "cf.delegation" if !s.dnspod_nameservers.is_empty()=>format!("在 CF 的 {parent} 区加 NS 记录, 名称填 {name}, 内容分别填:\n  {}\n代理状态显示「仅 DNS」是正常的, NS 类型没有橙云开关。\n这一步只影响这一个名字, 父区其它记录和注册商那边都不用动。",s.dnspod_nameservers.join("\n  ")),
 "cf.cleanup" if !s.shadowed_records.is_empty()=>format!("到 CF 的 {parent} 区删掉这些记录, 它们已经被委派遮蔽、一条都不生效:\n  {}",s.shadowed_records.join("\n  ")),
 "teardown.cf_delegation" if !s.delegation.is_empty()=>format!("到 CF 的 {parent} 区删掉名称为 {name} 的这几条 NS 记录:\n  {}\n删完 {host} 立刻停止解析, 后面几步只是清残留。",s.delegation.join("\n  ")),
 "teardown.dnspod_records" if !s.records.is_empty()=>{
 let (mine,others):(Vec<_>,Vec<_>)=s.records.iter().partition(|r|managed(h,&r.name,&r.line,&r.kind));
 let mut msg=if delegated(h){String::new()}else{format!("直托模式没有委派, 删掉这些线路记录 {host} 就不再解析了 —— 这就是停止解析的那一刀。\n")};
 msg+=&format!("DNSPod 的 {z} 里, 这些记录是本工具建的, 会被删掉:\n");
 let describe=|r:&Record|format!("  {} {} [{}] → {}\n",r.name,r.kind,r.line,r.value);
 if mine.is_empty(){msg+="  (已经没有了)\n"}for r in mine{msg+=&describe(r)}
 if !others.is_empty(){msg+=&format!("另外这 {} 条不是本工具建的, 一条都不动:\n",others.len());for r in others{msg+=&describe(r)}}
 msg
 }
 "teardown.dnspod_zone" if !s.dnspod_missing=>format!("到 DNSPod 把域名 {z} 整个删掉, 它下面现存的 {} 条记录会一起没。\n想留着这个域名自己接着用的话, 跳过这一步。",s.records.len()),
 "teardown.saas_fallback" if !s.fallback_origin.is_empty()=>format!("{} 当前的回退源是 {} (状态 {})。\n这是整个区共享的设置, 区里只要还有别的自定义主机名就不能动 —— 删了它们会一起失效。\n程序会先数一遍, 只有确认区里已经没有别人才动手; 还有别人在用就跳过这一步。",h.saas_zone,s.fallback_origin,shown(&s.fallback_origin_status)),
 "teardown.cf_leftovers" if !s.parent_leftovers.is_empty()=>format!("到 CF 的 {parent} 区删掉这些由本工具写下的记录, 它们现在都没有作用了:\n  {}\n当初 DNSPod 要求把归属验证 TXT 加在别的主域名上的话, 那一条得自己去对应的区删。",s.parent_leftovers.join("\n  ")),
 "origin.sni_route"=>sni_instruction(h,s),
 _=>return
 }
}
fn sni_instruction(h: &Hostname, s: &Snapshot) -> String {
    let ch = &s.custom_hostname;
    let (origin, sni) = if !ch.custom_origin.is_empty() {
        (ch.custom_origin.clone(), ch.custom_origin_sni.clone())
    } else if let Some(o) = custom(h) {
        (o.value, o.sni)
    } else {
        Default::default()
    };
    if origin.is_empty() {
        return "这个域名当前没有自定义源服务器, 这一步可以直接确认完成。".into();
    }
    let sni = if sni.is_empty() { &origin } else { &sni };
    let addr = &ch.custom_origin_record.content;
    let (host, resolve) = if addr.is_empty() {
        (format!("{origin} 指向的那台机器"), String::new())
    } else {
        (
            format!("{origin} ({addr}) 那台机器"),
            format!("--resolve {sni}:443:{addr} "),
        )
    };
    format!("CF 回源到自定义源服务器时, Host 头是 {}, 但 TLS 握手用的 SNI 是 {sni}。\n源站上的 Traefik / Nginx 按名字路由, 匹配不到就直接 403 —— 跟证书、跟后端服务都没关系。\n\n要做的事: 到 {host} 上, 给 {sni} 这个名字加一条路由\n  Traefik: 加一个 rule 为 Host(`{sni}`) 的 router, service 指向哪个都行\n  Nginx:   加一个 server_name 为 {sni} 的 server 块\n指向哪个服务、有没有证书都无所谓, 只要它认得这个名字。\n\n加完自检 (返回不是 403 就算通了):\n  curl -sI {resolve}https://{sni}/\n\n这一步程序无法自动验证, 确认没问题后点「确认完成」。",h.hostname)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn direct() -> Hostname {
        Hostname {
            hostname: "img.example.com".into(),
            dnspod_domain: "example.com".into(),
            saas_zone: "example.net".into(),
            ..Default::default()
        }
    }
    fn keys(h: &Hostname, teardown: bool) -> Vec<String> {
        build(h, teardown).into_iter().map(|s| s.key).collect()
    }
    #[test]
    fn mode_switch_removes_parent_and_never_drops_direct_zone() {
        let mut h = direct();
        assert_eq!(
            keys(&h, false),
            [
                "saas.fallback_origin",
                "saas.custom_hostname",
                "dnspod.zone",
                "dnspod.dcv_txt",
                "dnspod.routes",
                "saas.cert"
            ]
        );
        assert_eq!(
            keys(&h, true),
            [
                "teardown.dnspod_records",
                "teardown.saas_custom_hostname",
                "teardown.saas_fallback"
            ]
        );
        assert_eq!(route_name(&h), "img");
        h.parent_zone = "example.com".into();
        h.dnspod_domain.clear();
        assert_eq!(route_name(&h), "@");
        assert_eq!(
            keys(&h, true),
            [
                "teardown.cf_delegation",
                "teardown.dnspod_records",
                "teardown.dnspod_zone",
                "teardown.saas_custom_hostname",
                "teardown.saas_fallback",
                "teardown.cf_leftovers"
            ]
        );
        assert!(keys(&h, false).contains(&"cf.delegation".to_owned()));
    }
    #[test]
    fn legacy_plan_reused_without_losing_skip_or_start() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = App::open(tmp.path())?;
        app.db.lock().execute_batch("INSERT INTO hostname(id,hostname,parent_zone,enabled) VALUES(1,'img.example.com','example.com',1);
 INSERT INTO plan(id,hostname_id,kind,status) VALUES(12,1,'','running');
 INSERT INTO step(id,plan_id,seq,key,title,mode,status,started_at,verifiable) VALUES(13,12,1,'dnspod.zone','old','manual','skipped','2025-01-01T01:02:03+08:00',1);")?;
        assert_eq!(create(&app, 1, "setup")?, 12);
        let before = db::plan(&app.db.lock(), 12)?;
        assert_eq!(before.steps.len(), 4);
        app.db.lock().execute(
            "UPDATE hostname SET parent_zone='',dnspod_domain='example.com' WHERE id=1",
            [],
        )?;
        assert_eq!(create(&app, 1, "")?, 12);
        let after = db::plan(&app.db.lock(), 12)?;
        assert_eq!(after.steps.len(), 2);
        assert_eq!(after.steps[0].id, 13);
        assert_eq!(after.steps[0].status, "skipped");
        assert_eq!(after.steps[0].started_at, before.steps[0].started_at);
        assert_ne!(after.steps[0].title, before.steps[0].title);
        let teardown = create(&app, 1, "teardown")?;
        assert_ne!(teardown, 12);
        let req = Request {
            action: "reset".into(),
            step_id: 13,
            ..Default::default()
        };
        assert!(mark(&app, teardown, &req).is_err());
        let view = refresh(&app, teardown)?;
        assert_eq!(view["plan"]["steps"][0]["status"], "waiting");
        assert!(view["report"]["snapshot"]["fetchErrors"]["dnspod"].is_string());
        assert_eq!(refresh(&app, 12)?["plan"]["steps"][0]["status"], "skipped");
        mark(&app, 12, &req)?;
        assert!(db::plan(&app.db.lock(), 12)?.steps[0].started_at.is_none());
        Ok(())
    }
    #[test]
    fn drift_and_ownership() {
        let mut h = direct();
        let mut s = Snapshot {
            dnspod_dns_status: "DNS_ERROR".into(),
            fallback_origin_status: "active".into(),
            fallback_origin: "real.example.net".into(),
            ..Default::default()
        };
        s.custom_hostname.exists = true;
        let has =
            |h: &Hostname, s: &Snapshot, code: &str| evaluate(h, s).iter().any(|f| f.code == code);
        assert!(has(&h, &s, "dnspod.ns_unpointed"));
        assert!(!has(&h, &s, "delegation.missing"));
        assert!(!has(&h, &s, "saas.fallback_mismatch"));
        h.routes.push(Route {
            line: "其他".into(),
            kind: "saas_fallback".into(),
            value: "wrong.example.net".into(),
            ..Default::default()
        });
        assert!(has(&h, &s, "saas.fallback_mismatch"));
        h.routes.push(Route {
            line: "默认".into(),
            kind: "saas_fallback".into(),
            value: "REAL.EXAMPLE.NET.".into(),
            ..Default::default()
        });
        assert!(!has(&h, &s, "saas.fallback_mismatch"));
        h.routes.push(Route {
            line: "境外".into(),
            kind: "saas_custom".into(),
            value: "custom.example.net".into(),
            ..Default::default()
        });
        assert!(has(&h, &s, "saas.custom_origin_mismatch"));
        s.custom_hostname.custom_origin = "CUSTOM.EXAMPLE.NET.".into();
        assert!(!has(&h, &s, "saas.custom_origin_mismatch"));
        h.parent_zone = "example.com".into();
        assert!(has(&h, &s, "delegation.missing"));
        assert!(!has(&h, &s, "dnspod.ns_unpointed"));
    }
    #[test]
    fn same_name_different_txt_values_are_independent() {
        let h = direct();
        let mut s = Snapshot::default();
        for v in ["x", "y"] {
            s.custom_hostname.dcv_txt.push(Txt {
                name: "_acme-challenge.img.example.com".into(),
                value: v.into(),
            });
        }
        s.records.push(Record {
            name: "_acme-challenge.img".into(),
            kind: "TXT".into(),
            value: "\"x\"".into(),
            ..Default::default()
        });
        let missing = missing_txt(&h, &s);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].value, "y");
    }
}
