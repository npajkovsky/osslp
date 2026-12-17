//! Integration tests for [`QueryClient`] against a mock server, using the
//! same fixtures as `omc-tools/QueryApp/t/query_data` so the payloads match
//! what `query.psgi` actually serves.
//!
//! wiremock 0.6 hands `MockServer::start()` instances out of a shared pool
//! and recycles them on drop: every test must hold its server until it ends
//! (hence the `_server` bindings) or concurrent tests will receive the same
//! server and requests will cross.

use osslp_query_client::{Error, Id, PersonRef, QueryClient};
use serde_json::{json, Value};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const NIKOLA_IDS: &str =
    r#"[{"fullname":"Nikola Pajkovsky"},"Nikola","nikolap@openssl.org","Burn paper burn"]"#;
const DOE_IDS: &str = r#"[{"fullname":"Jöhn Döe"},"Jöhn"]"#;
const NIKOLA_PERSON: &str = r#"{"ids":[{"fullname":"Nikola Pajkovsky"},"Nikola","nikolap@openssl.org","Burn paper burn"],"memberof":{"writers":1950,"scifi":1950},"tags":{"author":"Nikola Pajkovsky <nikolap@openssl.org>"}}"#;
const DOE_PERSON: &str =
    r#"{"ids":[{"fullname":"Jöhn Döe"},"Jöhn"],"memberof":{"writers":[1891,1940]}}"#;

async fn serve(status: u16, body: impl Into<String>) -> (MockServer, QueryClient) {
    let server = MockServer::start().await;
    let client = client_for_with_body(&server, status, body).await;
    (server, client)
}

async fn client_for_with_body(
    server: &MockServer,
    status: u16,
    body: impl Into<String>,
) -> QueryClient {
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body.into()))
        .mount(server)
        .await;
    QueryClient::new(server.uri()).unwrap()
}

fn body_string(status: u16, body: impl Into<String>) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_string(body.into())
}

async fn single_request_path(server: &MockServer) -> String {
    let requests = server
        .received_requests()
        .await
        .expect("request log is available while the server is alive");
    assert_eq!(requests.len(), 1, "expected exactly one request");
    requests[0].url.path().to_string()
}

#[tokio::test]
async fn list_people_decodes_identity_lists() {
    let body = format!("[{NIKOLA_IDS},{DOE_IDS}]");
    let (server, client) = serve(200, body).await;
    let people = client.list_people().await.unwrap();
    assert_eq!(people.len(), 2);
    assert_eq!(people[0][0], Id::typed("fullname", "Nikola Pajkovsky"));
    assert_eq!(people[0][2], Id::plain("nikolap@openssl.org"));
    assert_eq!(people[1][1], Id::plain("Jöhn"));
    assert_eq!(single_request_path(&server).await, "/0/People");
}

#[tokio::test]
async fn list_people_empty_on_no_content() {
    let (_server, client) = serve(204, "").await;
    assert!(client.list_people().await.unwrap().is_empty());
}

#[tokio::test]
async fn find_person_by_typed_fullname() {
    let (server, client) = serve(200, NIKOLA_PERSON).await;
    let person = client
        .find_person(PersonRef::fullname("Nikola Pajkovsky"))
        .await
        .unwrap()
        .expect("person found");
    assert_eq!(person.ids[0], Id::typed("fullname", "Nikola Pajkovsky"));
    assert_eq!(person.ids[2], Id::plain("nikolap@openssl.org"));
    assert_eq!(person.memberof.get("writers"), Some(&json!(1950)));
    assert_eq!(
        person.tag("author"),
        Some(&Value::String(
            "Nikola Pajkovsky <nikolap@openssl.org>".into()
        ))
    );
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/fullname:Nikola%20Pajkovsky"
    );
}

#[tokio::test]
async fn find_person_by_plain_name() {
    let (server, client) = serve(200, NIKOLA_PERSON).await;
    let person = client.find_person("Nikola Pajkovsky").await.unwrap();
    assert!(person.is_some());
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/Nikola%20Pajkovsky"
    );
}

#[tokio::test]
async fn find_person_encodes_non_ascii_names() {
    let (server, client) = serve(200, DOE_PERSON).await;
    let person = client
        .find_person(PersonRef::fullname("Jöhn Döe"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(person.member_dates("writers"), vec!["1891", "1940"]);
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/fullname:J%C3%B6hn%20D%C3%B6e"
    );
}

#[tokio::test]
async fn find_person_github_ref() {
    let (server, client) = serve(200, NIKOLA_PERSON).await;
    client
        .find_person(PersonRef::github("npajkovsky"))
        .await
        .unwrap();
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/github:npajkovsky"
    );
}

#[tokio::test]
async fn find_person_unknown_returns_none() {
    let (_server, client) = serve(204, "").await;
    assert!(client.find_person("Jay Luser").await.unwrap().is_none());
}

#[tokio::test]
async fn membership_parses_group_map() {
    let (server, client) = serve(200, r#"{"writers":1950,"scifi":1950}"#).await;
    let membership = client
        .membership(PersonRef::fullname("Nikola Pajkovsky"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(membership.get("writers"), Some(&json!(1950)));
    assert_eq!(membership.get("scifi"), Some(&json!(1950)));
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/fullname:Nikola%20Pajkovsky/Membership"
    );
}

#[tokio::test]
async fn membership_unknown_returns_none() {
    let (_server, client) = serve(204, "").await;
    assert!(client.membership("Jay Luser").await.unwrap().is_none());
}

#[tokio::test]
async fn is_member_of_single_date() {
    let (server, client) = serve(200, "[1950]").await;
    let date = client
        .is_member_of("Nikola Pajkovsky", "scifi")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(date, json!(1950));
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/Nikola%20Pajkovsky/IsMemberOf/scifi"
    );
}

#[tokio::test]
async fn is_member_of_multiple_dates_stays_wrapped_value() {
    let (_server, client) = serve(200, "[[1891,1940]]").await;
    let date = client
        .is_member_of(PersonRef::fullname("Jöhn Döe"), "writers")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(date, json!([1891, 1940]));
}

#[tokio::test]
async fn is_member_of_unknown_returns_none() {
    let (_server, client) = serve(204, "").await;
    assert!(client
        .is_member_of("Jay Luser", "scifi")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn find_person_tag_returns_value() {
    let (server, client) = serve(200, r#"["Nikola Pajkovsky <nikolap@openssl.org>"]"#).await;
    let tag = client
        .find_person_tag("Nikola Pajkovsky", "author")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tag, json!("Nikola Pajkovsky <nikolap@openssl.org>"));
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/Nikola%20Pajkovsky/ValueOfTag/author"
    );
}

#[tokio::test]
async fn find_person_tag_encodes_colons_in_tags() {
    let (server, client) = serve(200, r#"["v"]"#).await;
    client
        .find_person_tag("Nikola Pajkovsky", "tag:sub")
        .await
        .unwrap();
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/Nikola%20Pajkovsky/ValueOfTag/tag:sub"
    );
}

#[tokio::test]
async fn person_clas_lists_identities() {
    let (server, client) = serve(200, r#"["nikolap@openssl.org"]"#).await;
    let clas = client
        .person_clas(PersonRef::fullname("Nikola Pajkovsky"))
        .await
        .unwrap();
    assert_eq!(clas, vec!["nikolap@openssl.org"]);
    assert_eq!(
        single_request_path(&server).await,
        "/0/Person/fullname:Nikola%20Pajkovsky/HasCLA"
    );
}

#[tokio::test]
async fn person_clas_empty_on_no_content() {
    let (_server, client) = serve(204, "").await;
    assert!(client.person_clas("Jay Luser").await.unwrap().is_empty());
}

#[tokio::test]
async fn has_cla_true_with_numeric_payload() {
    let (_server, client) = serve(200, "[1]").await;
    assert!(client.has_cla("nikolap@openssl.org").await.unwrap());
}

#[tokio::test]
async fn has_cla_true_with_boolean_payload() {
    let (_server, client) = serve(200, "[true]").await;
    assert!(client.has_cla("Nikolap@OpenSSL.org").await.unwrap());
}

#[tokio::test]
async fn has_cla_false_on_no_content() {
    let (_server, client) = serve(204, "").await;
    assert!(!client.has_cla("jluser@example.invalid").await.unwrap());
}

#[tokio::test]
async fn has_cla_rejects_malformed_identity_without_network() {
    let server = MockServer::start().await;
    let client = QueryClient::new(server.uri()).unwrap();
    let err = client.has_cla("not-an-email").await.unwrap_err();
    assert!(
        matches!(err, Error::BadRequest { .. }),
        "expected local BadRequest, got {err:?}"
    );
    assert!(server
        .received_requests()
        .await
        .expect("request log is available while the server is alive")
        .is_empty());
}

#[tokio::test]
async fn has_cla_maps_server_bad_request() {
    let (_server, client) = serve(400, "Malformed identity").await;
    let err = client.has_cla("nikolap@openssl.org").await.unwrap_err();
    assert!(
        matches!(err, Error::BadRequest { ref body } if body.contains("Malformed identity")),
        "expected server BadRequest, got {err:?}"
    );
}

#[tokio::test]
async fn members_of_parses_identity_arrays() {
    let body = format!("[{NIKOLA_IDS},{DOE_IDS}]");
    let (server, client) = serve(200, body).await;
    let members = client.members_of("writers").await.unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0][0], Id::typed("fullname", "Nikola Pajkovsky"));
    assert_eq!(members[1][0], Id::typed("fullname", "Jöhn Döe"));
    assert_eq!(
        single_request_path(&server).await,
        "/0/Group/writers/Members"
    );
}

#[tokio::test]
async fn members_of_encodes_group_and_empty_on_no_content() {
    let (server, client) = serve(204, "").await;
    assert!(client
        .members_of("couch potatoes")
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        single_request_path(&server).await,
        "/0/Group/couch%20potatoes/Members"
    );
}

#[tokio::test]
async fn group_clas_lists_emails() {
    let (server, client) = serve(200, r#"["nikolap@openssl.org"]"#).await;
    let clas = client.group_clas("writers").await.unwrap();
    assert_eq!(clas, vec!["nikolap@openssl.org"]);
    assert_eq!(single_request_path(&server).await, "/0/Group/writers/CLAs");
}

#[tokio::test]
async fn group_clas_empty_on_no_content() {
    let (_server, client) = serve(204, "").await;
    assert!(client.group_clas("couchpotatoes").await.unwrap().is_empty());
}

#[tokio::test]
async fn list_clas_parses_sorted_identities() {
    let (server, client) = serve(200, r#"["nikola@pajkovsky.cz","nikolap@openssl.org"]"#).await;
    let clas = client.list_clas().await.unwrap();
    assert_eq!(clas, vec!["nikola@pajkovsky.cz", "nikolap@openssl.org"]);
    assert_eq!(single_request_path(&server).await, "/0/CLAs");
}

#[tokio::test]
async fn unknown_route_maps_to_status_error() {
    let server = MockServer::start().await;
    let client = QueryClient::new(server.uri()).unwrap();
    let err = client.list_people().await.unwrap_err();
    assert!(
        matches!(err, Error::Status { ref status, .. } if status.as_u16() == 404),
        "expected Status(404), got {err:?}"
    );
}

#[tokio::test]
async fn server_error_maps_to_status_error() {
    let (_server, client) = serve(500, "boom").await;
    let err = client.list_clas().await.unwrap_err();
    assert!(
        matches!(err, Error::Status { ref status, .. } if status.as_u16() == 500),
        "expected Status(500), got {err:?}"
    );
}

#[tokio::test]
async fn invalid_json_maps_to_decode_error() {
    let (_server, client) = serve(200, "not json").await;
    let err = client.list_clas().await.unwrap_err();
    assert!(
        matches!(err, Error::Decode { status: 200, .. }),
        "expected Decode error, got {err:?}"
    );
}

#[tokio::test]
async fn base_url_may_include_mount_prefix() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(body_string(200, r#"["cla@example.com"]"#))
        .mount(&server)
        .await;
    let client = QueryClient::new(format!("{}/mounted/prefix/", server.uri())).unwrap();
    let clas = client.list_clas().await.unwrap();
    assert_eq!(clas, vec!["cla@example.com"]);
    assert_eq!(single_request_path(&server).await, "/mounted/prefix/0/CLAs");
}

#[tokio::test]
async fn get_raw_fetches_other_versions_verbatim() {
    let (server, client) = serve(200, r#"{"ok":true}"#).await;
    let value = client.get_raw("/1/Future/route").await.unwrap().unwrap();
    assert_eq!(value, json!({"ok": true}));
    assert_eq!(single_request_path(&server).await, "/1/Future/route");
}

#[tokio::test]
async fn get_raw_none_on_no_content() {
    let (_server, client) = serve(204, "").await;
    assert!(client.get_raw("/1/Future/route").await.unwrap().is_none());
}

#[tokio::test]
async fn base_url_query_and_fragment_are_ignored() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(body_string(200, "[]"))
        .mount(&server)
        .await;
    let client = QueryClient::new(format!("{}?ignored=1#frag", server.uri())).unwrap();
    client.list_people().await.unwrap();
    assert_eq!(single_request_path(&server).await, "/0/People");
}

#[tokio::test]
async fn contributor_lookup_parses_names_and_company() {
    let body = r#"{"full_name":"Nikola Pajkovsky","public_name":"","email":"nikolap@openssl.org","company":{"name":"Remote Technology Czech s.r.o.","alias":"OpenSSL"}}"#;
    let (server, client) = serve(200, body).await;
    let contributor = client
        .contributor("nikolap@openssl.org")
        .await
        .unwrap()
        .expect("found");
    assert_eq!(contributor.email, "nikolap@openssl.org");
    assert_eq!(contributor.full_name.as_deref(), Some("Nikola Pajkovsky"));
    assert_eq!(contributor.public_name.as_deref(), Some(""));
    let company = contributor.company.unwrap();
    assert_eq!(
        company.name.as_deref(),
        Some("Remote Technology Czech s.r.o.")
    );
    assert_eq!(company.alias.as_deref(), Some("OpenSSL"));
    assert_eq!(
        single_request_path(&server).await,
        "/v1/contributor/nikolap@openssl.org"
    );
}

#[tokio::test]
async fn contributor_empty_company_object_parses_to_default() {
    let (_, client) = serve(
        200,
        r#"{"full_name":"X","public_name":"","email":"x@y.z","company":{}}"#,
    )
    .await;
    let contributor = client.contributor("x@y.z").await.unwrap().unwrap();
    let company = contributor.company.unwrap();
    assert_eq!(company.name, None);
    assert_eq!(company.alias, None);
}

#[tokio::test]
async fn contributor_unknown_is_none_on_404() {
    let (_server, client) = serve(404, "").await;
    assert!(client
        .contributor("unknown@nowhere.example")
        .await
        .unwrap()
        .is_none());
}

const CONTRIBUTORS_PAGE: &str = r#"{
  "a@b.c": {"email": "a@b.c", "public_name": "", "full_name": "A B", "company": null,
            "github": null, "emails": null, "committer_since": null, "committer_until": null},
  "c@d.e": {"email": "c@d.e", "public_name": "C", "full_name": "C D",
            "company": {"name": "Acme", "alias": "AC"}, "github": "cd",
            "emails": ["c@d.e"], "committer_since": "2026-07-22", "committer_until": null}
}"#;

#[tokio::test]
async fn contributors_page_parses_bare_map_deployment_shape() {
    let (server, client) = serve(200, CONTRIBUTORS_PAGE).await;
    let page = client.contributors(1).await.unwrap().expect("page 1");
    assert_eq!(page.len(), 2);
    assert_eq!(page["c@d.e"].github.as_deref(), Some("cd"));
    assert_eq!(page["c@d.e"].committer_since.as_deref(), Some("2026-07-22"));
    assert!(page["a@b.c"].company.is_none());
    let request = &server.received_requests().await.unwrap()[0];
    assert_eq!(request.url.path(), "/v1/contributors");
    assert_eq!(request.url.query(), Some("page=1"));
}

#[tokio::test]
async fn contributors_page_parses_wrapped_shape() {
    let body = format!(r#"{{"contributors":{CONTRIBUTORS_PAGE}}}"#);
    let (_server, client) = serve(200, body).await;
    let page = client.contributors(2).await.unwrap().expect("page 2");
    assert_eq!(page.len(), 2);
}

#[tokio::test]
async fn contributors_beyond_last_page_is_none() {
    let (_server, client) = serve(404, "No more contributors pages").await;
    assert!(client.contributors(99).await.unwrap().is_none());
}

const GROUP_DETAIL: &str = r#"{
  "id": "2664afe2-ba08-460a-81e9-7fb697eed651",
  "name": "commit",
  "members": [
    {
      "id": "e5f...",
      "name": "Nikola Pajkovsky",
      "country": "CZ",
      "joined_at": null,
      "github": "npajkovsky",
      "ghe": "nikolap",
      "nick": "Nikola",
      "rev": "Nikola Pajkovsky <nikolap@openssl.org>",
      "pgp": "0000 0000",
      "emails": ["nikolap@openssl.org", "nikola@pajkovsky.cz"],
      "identities": ["nikolap"],
      "memberships": [
        {"group": "commit", "since": "2014-04-25", "until": null, "active": true},
        {"group": "commit-alumni", "since": "2020-01-01", "until": "2021-01-01", "active": false}
      ],
      "icla_emails": ["nikolap@openssl.org"],
      "membership": {"group": "commit", "since": "2014-04-25", "until": null, "active": true}
    }
  ]
}"#;

#[tokio::test]
async fn group_details_parses_roster_with_history() {
    let (server, client) = serve(200, GROUP_DETAIL).await;
    let detail = client
        .group_details("commit")
        .await
        .unwrap()
        .expect("found");
    assert_eq!(detail.name, "commit");
    assert_eq!(detail.members.len(), 1);
    let member = &detail.members[0];
    assert_eq!(member.person.github.as_deref(), Some("npajkovsky"));
    assert_eq!(
        member.person.emails,
        vec!["nikolap@openssl.org", "nikola@pajkovsky.cz"]
    );
    assert_eq!(member.person.icla_emails, vec!["nikolap@openssl.org"]);
    assert_eq!(member.membership.group, "commit");
    assert_eq!(member.membership.since.as_deref(), Some("2014-04-25"));
    assert!(member.membership.active);
    let alumni = member
        .person
        .memberships
        .iter()
        .find(|m| m.group == "commit-alumni")
        .unwrap();
    assert_eq!(alumni.until.as_deref(), Some("2021-01-01"));
    assert!(!alumni.active);
    assert_eq!(single_request_path(&server).await, "/v1/group/commit");
}

#[tokio::test]
async fn group_details_unknown_is_none_on_404() {
    let (_server, client) = serve(404, "").await;
    assert!(client
        .group_details("no-such-group")
        .await
        .unwrap()
        .is_none());
}
