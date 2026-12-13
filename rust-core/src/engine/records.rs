use super::*;
use std::net::IpAddr;
pub(super) fn normalize(s: &str) -> String {
    let s = s.trim();
    s.strip_suffix('.').unwrap_or(s).to_lowercase()
}
pub(super) fn same(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
}
pub(super) fn relative(name: &str, z: &str) -> String {
    let n = normalize(name);
    let z = normalize(z);
    if n == z {
        "@".into()
    } else {
        n.strip_suffix(&format!(".{z}")).unwrap_or(&n).into()
    }
}
pub(super) fn route_name(h: &Hostname) -> String {
    relative(&h.hostname, zone(h))
}
pub(super) fn same_target(a: &str, b: &str) -> bool {
    match (a.trim().parse::<IpAddr>(), b.trim().parse::<IpAddr>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => same(a, b),
    }
}
pub(super) fn record_type(v: &str) -> &'static str {
    match v.trim().parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => "A",
        Ok(IpAddr::V6(_)) => "AAAA",
        _ => "CNAME",
    }
}
pub(super) fn is_target(k: &str) -> bool {
    matches!(k.to_ascii_uppercase().as_str(), "A" | "AAAA" | "CNAME")
}
pub(super) fn managed(h: &Hostname, name: &str, line: &str, k: &str) -> bool {
    match k {
        "A" | "AAAA" | "CNAME" => {
            same(name, &route_name(h)) && h.routes.iter().any(|r| r.line == line)
        }
        "TXT" => ["_acme-challenge", "_cf-custom-hostname"]
            .iter()
            .any(|p| same(name, &relative(&format!("{p}.{}", h.hostname), zone(h)))),
        _ => false,
    }
}
pub(super) fn expected(r: &Route, s: &Snapshot) -> Result<Vec<String>> {
    let o = target(r).context("线路既没引用回源, 也没填落点值")?;
    let values: Vec<_> = o
        .value
        .split([',', '，', ';', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .collect();
    if !values.is_empty() {
        return Ok(values);
    }
    if matches!(o.kind.as_str(), "saas_custom" | "saas_fallback") {
        ensure!(
            !s.fallback_origin.is_empty(),
            "这条线路没填落点值, 而 SaaS 区也还没设置回退源"
        );
        return Ok(vec![s.fallback_origin.clone()]);
    }
    bail!("回源 {} 没有填落点值", o.name)
}
#[derive(Debug, Clone)]
pub(super) struct Want {
    pub kind: &'static str,
    pub value: String,
}
impl Want {
    pub fn describe(&self) -> String {
        format!("{} {}", self.kind, self.value)
    }
    pub fn new_record(&self, name: &str, line: &str, ttl: u64) -> dp::NewRecord {
        dp::NewRecord {
            sub_domain: name.into(),
            kind: self.kind.into(),
            line: line.into(),
            value: self.value.clone(),
            ttl,
            priority: None,
        }
    }
}
#[derive(Default, Debug)]
pub(super) struct LinePlan {
    pub line: String,
    pub want: Vec<Want>,
    pub existing: Vec<usize>,
    pub create: Vec<Want>,
    pub modify: Vec<(usize, Want)>,
    pub delete: Vec<usize>,
}
impl LinePlan {
    pub fn reshapes(&self, records: &[Record]) -> bool {
        !self.delete.is_empty()
            || self
                .modify
                .iter()
                .any(|(i, w)| !records[*i].kind.eq_ignore_ascii_case(w.kind))
    }
}
// Reserve same-type matches before reusing surplus records for type changes.
// CNAME and A/AAAA cannot coexist on the same line.
pub(super) fn plan_line(
    records: &[Record],
    name: &str,
    line: &str,
    values: Vec<String>,
) -> Result<LinePlan> {
    let mut p = LinePlan {
        line: line.into(),
        ..Default::default()
    };
    let mut by_type = BTreeMap::new();
    for (i, r) in records
        .iter()
        .enumerate()
        .filter(|(_, r)| same(&r.name, name) && r.line == line && is_target(&r.kind))
    {
        let k = r.kind.to_ascii_uppercase();
        ensure!(
            by_type.insert(k.clone(), i).is_none(),
            "线路「{line}」下有多条 {k} 记录, 说不清该以哪条为准"
        );
        p.existing.push(i)
    }
    let mut pending = vec![];
    for value in values {
        let kind = record_type(&value);
        ensure!(
            !p.want.iter().any(|w| w.kind == kind),
            "线路「{line}」的落点里有多个 {kind} 地址, 每个协议族只能填一个"
        );
        let w = Want { kind, value };
        p.want.push(w.clone());
        if let Some(i) = by_type.remove(kind) {
            if !same_target(&records[i].value, &w.value) {
                p.modify.push((i, w))
            }
        } else {
            pending.push(w)
        }
    }
    let mut spare: Vec<_> = by_type.into_values().collect();
    spare.sort_unstable();
    let mut spare = spare.into_iter();
    for w in pending {
        if let Some(i) = spare.next() {
            p.modify.push((i, w))
        } else {
            p.create.push(w)
        }
    }
    p.delete = spare.collect();
    Ok(p)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn record(k: &str, v: &str) -> Record {
        Record {
            name: "www".into(),
            line: "默认".into(),
            kind: k.into(),
            value: v.into(),
            ..Default::default()
        }
    }
    #[test]
    fn dual_stack() {
        let rs = [record("CNAME", "old.test")];
        let p = plan_line(
            &rs,
            "www",
            "默认",
            vec!["192.0.2.1".into(), "2001:db8::1".into()],
        )
        .unwrap();
        assert!(p.reshapes(&rs));
        assert_eq!(p.modify[0].1.kind, "A");
        assert_eq!(p.create[0].kind, "AAAA");
        assert!(p.delete.is_empty());
    }
    #[test]
    fn mapped_ipv6_keeps_aaaa_during_reconciliation() {
        let p = plan_line(
            &[],
            "www",
            "默认",
            vec!["192.0.2.1".into(), "::ffff:192.0.2.2".into()],
        )
        .unwrap();
        assert_eq!(p.create[0].kind, "A");
        assert_eq!(p.create[1].kind, "AAAA");
    }
    #[test]
    fn ipv6() {
        let rs = [record("AAAA", "2001:0db8::1"), record("A", "192.0.2.1")];
        let p = plan_line(&rs, "WWW.", "默认", vec!["2001:db8::1".into()]).unwrap();
        assert!(p.modify.is_empty());
        assert_eq!(p.delete, vec![1]);
    }
    #[test]
    fn duplicate() {
        assert!(plan_line(&[record("A", "a"), record("a", "b")], "www", "默认", vec![]).is_err());
    }
    #[test]
    fn scope() {
        let h = Hostname {
            hostname: "www.example.com".into(),
            dnspod_domain: "example.com".into(),
            routes: vec![Route {
                line: "默认".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(managed(&h, "www", "默认", "A"));
        assert!(!managed(&h, "@", "默认", "A"));
        assert!(!managed(&h, "www", "境外", "AAAA"));
        assert!(managed(&h, "_acme-challenge.www", "默认", "TXT"));
        assert!(!managed(&h, "_acme-challenge", "默认", "TXT"));
    }
}
