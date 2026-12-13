//! Real HTTP framing against local fixtures; no credentials or network accounts required.
use super::{cloudflare as cf, dnspod as dp};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

struct Request {
    line: String,
    headers: String,
    body: Value,
}
fn mock(replies: Vec<(u16, Value)>) -> (String, thread::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, reply) in replies {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("mock accept: {e}"),
                }
            };
            // Windows 上 accept 出来的套接字会继承监听套接字的非阻塞模式。
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = String::new();
            let mut length = 0;
            loop {
                let mut header = String::new();
                assert!(reader.read_line(&mut header).unwrap() > 0);
                if header == "\r\n" {
                    break;
                }
                let h = header.to_ascii_lowercase();
                if let Some(l) = h.strip_prefix("content-length:") {
                    length = l.trim().parse().unwrap()
                }
                headers.push_str(&h)
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let body = if length > 0 {
                serde_json::from_slice(&bytes).unwrap()
            } else {
                Value::Null
            };
            requests.push(Request {
                line,
                headers,
                body,
            });
            let reply = reply.to_string();
            write!(socket,"HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).unwrap();
        }
        requests
    });
    (base, handle)
}
fn success(result: Value) -> (u16, Value) {
    (200, json!({"success":true,"result":result}))
}
fn dp_reply(result: Value) -> (u16, Value) {
    (200, json!({"Response":result}))
}
fn dp_err(code: &str) -> (u16, Value) {
    dp_reply(json!({"Error":{"Code":code,"Message":"fixture"}}))
}
#[test]
fn cloudflare_envelope_and_safe_filter() {
    let (base, mock) = mock(vec![
        success(
            json!([{"comment":null},{"comment":"manual"},{"comment":"splitdns 回源落点","id":"r"}]),
        ),
        (404, json!({"success":false})),
        (404, json!({"success":false})),
        (
            403,
            json!({"success":false,"errors":[{"code":100,"message":"forbidden"}]}),
        ),
        (
            200,
            json!({"success":false,"errors":[{"code":1456,"message":"restricted"}]}),
        ),
    ]);
    let mut c = cf::Client::new("fake").unwrap();
    c.base = base;
    let rs = c.records_by_comment("z", "splitdns").unwrap();
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].id, "r");
    c.delete_record("z", "r").unwrap();
    assert_eq!(c.get_fallback_origin("z").unwrap().origin, "");
    assert_eq!(
        c.delete_record("z", "r").unwrap_err().to_string(),
        "CF 返回错误 (HTTP 403): 100 forbidden"
    );
    assert!(c
        .update_custom_origin("z", "a", "x", "s")
        .unwrap_err()
        .to_string()
        .contains("企业版"));
    let req = mock.join().unwrap();
    assert!(req[0].line.contains("comment.startswith=splitdns"));
    assert!(req[0].headers.contains("authorization: bearer fake"));
    assert_eq!(
        req[4].body,
        json!({"custom_origin_server":"x","custom_origin_sni":"s"})
    );
}
#[test]
fn shared_resources_are_listed_to_the_last_page() {
    let (base, mock) = mock(vec![
        success(json!(vec![json!({"hostname":"a.test"}); 50])),
        success(json!([{"hostname":"last.test","custom_origin_server":"shared.test"}])),
        success(json!(vec![json!({"comment":"splitdns"}); 100])),
        success(json!([{"comment":"splitdns 委派","id":"last"}])),
    ]);
    let mut c = cf::Client::new("mock").unwrap();
    c.base = base;
    let hosts = c.list_custom_hostnames("z").unwrap();
    assert_eq!(hosts[50].custom_origin_server, "shared.test");
    let records = c.records_by_comment("z", "splitdns").unwrap();
    assert_eq!(records[100].id, "last");
    let req = mock.join().unwrap();
    assert!(req[1].line.contains("page=2") && req[3].line.contains("page=2"));
}
#[test]
fn cloudflare_pagination_and_writes() {
    let (base, mock) = mock(vec![
        success(json!(vec![json!({"name":"example.test"}); 50])),
        success(json!([{"name":"last.test"}])),
        success(json!({"id":"rec"})),
        success(
            json!({"ssl":{"validation_records":[{"txt_name":"n","txt_value":"1"},{"txt_name":"n","txt_value":"2"}],"validation_errors":null}}),
        ),
        success(Value::Null),
    ]);
    let mut c = cf::Client::new("mock").unwrap();
    c.base = base;
    assert_eq!(c.list_zone_names().unwrap()[50], "last.test");
    c.create_record(
        "z",
        cf::NewRecord {
            kind: "NS".into(),
            name: "a.test".into(),
            content: "ns.test".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let host = c
        .create_custom_hostname("z", "a.test", "origin.test", "ORIGIN.test")
        .unwrap();
    assert_eq!(host.ssl.validation_records.len(), 2);
    c.update_custom_origin("z", "a", "", "").unwrap();
    let req = mock.join().unwrap();
    assert!(req[1].line.contains("page=2"));
    assert_eq!(
        req[2].body,
        json!({"name":"a.test","type":"NS","proxied":false,"content":"ns.test","ttl":1})
    );
    assert_eq!(
        req[3].body,
        json!({"hostname":"a.test","custom_origin_server":"origin.test","ssl":{"method":"txt","type":"dv","settings":{"min_tls_version":"1.2"}}})
    );
    assert_eq!(req[4].body, json!({"custom_origin_server":""}));
}
#[test]
fn tc3_fixed_vector() {
    // Independently derived with Python hashlib/hmac at 2024-01-01 00:00 UTC.
    let c = dp::Client::new("test-id", "test-key").unwrap();
    let now = chrono::DateTime::from_timestamp(1704067200, 0).unwrap();
    assert_eq!(c.authorization(now,"DescribeDomainList",br#"{"Limit":1}"#),
 "TC3-HMAC-SHA256 Credential=test-id/2024-01-01/dnspod/tc3_request, SignedHeaders=content-type;host;x-tc-action, Signature=0d7c7a8cfda565308f514cacec0935e5f824b1b868d31f78d2d3abe3d2eb9018");
}
#[test]
fn dnspod_error_classification_and_ownership() {
    let (base, mock) = mock(vec![
        dp_err("InvalidParameter.DomainExists"),
        dp_err("FailedOperation.Quhui"),
        dp_reply(json!({"Domain":"example.test","Subdomain":"_dnspod","Value":"v"})),
        dp_err("ResourceNotFound.DomainNotExists"),
        dp_err("AuthFailure.SecretIdNotFound"),
        dp_err("InvalidParameter.NoDataOfDomain"),
        dp_err("InvalidParameter.RecordIdInvalid"),
        dp_err("ResourceNotFound.NoDataOfRecord"),
        dp_err("AuthFailure.UnauthorizedOperation"),
    ]);
    let mut c = dp::Client::new("id", "key").unwrap();
    c.base = base;
    let d = "example.test";
    c.create_domain(d).unwrap();
    assert!(dp::needs_ownership_txt(&c.create_domain(d).unwrap_err()));
    assert_eq!(
        c.subdomain_ownership_txt(d).unwrap().fqdn,
        "_dnspod.example.test"
    );
    assert!(dp::is_domain_not_found(&c.describe_domain(d).unwrap_err()));
    assert!(!dp::is_domain_not_found(&c.describe_domain(d).unwrap_err()));
    c.delete_domain(d).unwrap();
    c.delete_record(d, 42).unwrap();
    assert!(c.list_records(d).unwrap().is_empty());
    assert!(c.delete_domain(d).is_err());
    let req = mock.join().unwrap();
    assert_eq!(req[2].body, json!({"DomainZone":d}));
    assert!(req[2]
        .headers
        .contains("x-tc-action: createsubdomainvalidatetxtvalue"));
    assert!(req[2].headers.contains("x-tc-version: 2021-03-23"));
}
#[test]
fn dnspod_paging_status_and_mx() {
    let (base, mock) = mock(vec![
        dp_reply(
            json!({"DomainInfo":{"DnspodNsList":[null,"ns.test"],"Status":"pause","DnsStatus":"DNS_ERROR"}}),
        ),
        dp_reply(
            json!({"RecordList":[{"RecordId":1,"Status":"ENABLE","TTL":600}],"RecordCountInfo":{"TotalCount":2}}),
        ),
        dp_reply(
            json!({"RecordList":[{"RecordId":2,"Status":"DISABLE"}],"RecordCountInfo":{"TotalCount":2}}),
        ),
        dp_err("InvalidParameter.RecordExists"),
        dp_reply(json!({"RequestId":"ok"})),
    ]);
    let mut c = dp::Client::new("id", "key").unwrap();
    c.base = base;
    let d = "example.test";
    let domain = c.describe_domain(d).unwrap();
    assert!(!domain.enabled);
    assert_eq!(domain.nameservers, ["ns.test"]);
    let rs = c.list_records(d).unwrap();
    assert!(rs[0].enabled);
    assert!(!rs[1].enabled);
    let r = dp::NewRecord {
        kind: "MX".into(),
        line: "默认".into(),
        sub_domain: "@".into(),
        value: "mail.test".into(),
        priority: Some(20),
        ttl: 0,
    };
    c.create_record(d, r.clone()).unwrap();
    c.modify_record(d, 2, r).unwrap();
    let req = mock.join().unwrap();
    assert_eq!(req[2].body["Offset"], 100);
    assert_eq!(
        req[3].body,
        json!({"Domain":d,"RecordLine":"默认","RecordType":"MX","SubDomain":"@","Value":"mail.test","TTL":600,"MX":20})
    );
    assert_eq!(req[4].body["RecordId"], 2);
}

#[test]
fn origin_completion_never_changes_an_existing_record() {
    use crate::{discover::ensure_origin_record, model::Origin};
    let (base, server) = mock(vec![
        success(json!([{"type":"A", "proxied":false}])),
        success(json!([{"type":"A", "proxied":true, "content":"192.0.2.20"}])),
        success(json!({"id":"new-aaaa"})),
        success(json!([{"type":"A", "proxied":true}, {"type":"AAAA", "proxied":true}])),
    ]);
    let mut client = cf::Client::new("mock").unwrap();
    client.base = base;
    let origin = Origin {
        value: "app.example.test".into(),
        address: "192.0.2.10,2001:db8::1".into(),
        ..Default::default()
    };
    let ensure = || ensure_origin_record(&client, "z", "example.test", &origin);
    assert!(ensure().unwrap_err().to_string().contains("灰云"));
    assert!(ensure().unwrap().contains("AAAA"));
    assert!(ensure().unwrap().is_empty());
    let req = server.join().unwrap();
    assert!(req[2].line.starts_with("POST /zones/z/dns_records "));
    assert_eq!(
        req[2].body,
        json!({
            "name":origin.value, "type":"AAAA", "content":"2001:db8::1",
            "ttl":1, "proxied":true, "comment":"splitdns 回源落点"
        })
    );
    for i in [0, 1, 3] {
        assert!(req[i].line.starts_with("GET "));
    }
}
