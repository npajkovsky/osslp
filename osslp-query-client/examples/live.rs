//! Live smoke test against the deployed CLA API (default
//! `https://api.openssl.org`).
//!
//! Usage: `cargo run --example live [base-url] [login]`

use osslp_query_client::{Id, PersonRef, QueryClient};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let base = args
        .next()
        .unwrap_or_else(|| "https://api.openssl.org".into());
    let login = args.next().unwrap_or_else(|| "npajkovsky".into());

    let client = QueryClient::new(&base)?;
    println!("base: {base}");

    let person = client.find_person(&login).await?;
    let Some(person) = person else {
        return Err(format!("{login}: not found").into());
    };
    println!("find_person({login}):\n{person:#?}");

    println!("membership: {:#?}", client.membership(&login).await?);

    for group in person.memberof.keys() {
        println!(
            "is_member_of({group}): {:?}",
            client.is_member_of(&login, group).await?
        );
    }

    for tag in person.tags.keys() {
        println!(
            "find_person_tag({tag}): {:?}",
            client.find_person_tag(&login, tag).await?
        );
    }

    let clas = client.person_clas(&login).await?;
    println!("person_clas: {clas:?}");
    for email in &clas {
        println!("has_cla({email}): {}", client.has_cla(email).await?);
    }

    println!(
        "find_person(github:{login}) via typed ref: {:?} (backend matches plain ids only)",
        client
            .find_person(PersonRef::github(&login))
            .await?
            .is_some()
    );

    for group in person.memberof.keys() {
        let members = client.members_of(group).await?;
        println!("members_of({group}): {} members", members.len());
        let group_clas = client.group_clas(group).await?;
        println!("group_clas({group}): {} cla emails", group_clas.len());
    }

    let people = client.list_people().await?;
    let found = people
        .iter()
        .any(|ids| ids.iter().any(|id| id.value() == Some(login.as_str())));
    println!(
        "list_people: {} people, contains {login}: {found}",
        people.len()
    );

    let all_clas = client.list_clas().await?;
    println!("list_clas: {} identities", all_clas.len());

    println!("all ids of {login}:");
    for id in &person.ids {
        match id {
            Id::Typed(map) => println!("  typed  {map:?}"),
            Id::Plain(s) => println!("  plain  {s}"),
        }
    }

    Ok(())
}
