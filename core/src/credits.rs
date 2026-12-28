//! Who made a song.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::Client;
use crate::error::Result;
use crate::web::{id_in, list, picture, text};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Person {
    /// Empty for those without a page.
    pub uri: String,
    pub name: String,
    /// What they did, such as "Producer".
    pub roles: String,
    pub cover_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Credits {
    /// Such as "Performed by", with those who did.
    pub groups: Vec<(String, Vec<Person>)>,
    /// Where this is known from.
    pub sources: Vec<String>,
}

fn read(answer: &Value) -> Credits {
    let person = |value: &Value| {
        let roles = list(value, "subroles").iter().filter_map(Value::as_str);
        Person {
            uri: text(value, "uri"),
            name: text(value, "name"),
            roles: roles.collect::<Vec<_>>().join(", "),
            cover_url: picture(&text(value, "image_uri")),
        }
    };
    let groups = list(answer, "role_credits").iter().map(|group| {
        let people = list(group, "artists").iter().map(person);
        let people = people.filter(|person| !person.name.is_empty()).collect();
        (text(group, "role_title"), people)
    });
    let sources = list(answer, "source_names").iter();
    Credits {
        groups: groups
            .filter(|(_, people): &(_, Vec<_>)| !people.is_empty())
            .collect(),
        sources: sources
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    }
}

impl Client {
    pub async fn credits(&self, track: &str) -> Result<Credits> {
        let id = id_in(track, "track")?;
        let path = format!("/track-credits-view/v0/experimental/{id}/credits");
        Ok(read(&self.json(http::Method::GET, &path, None).await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_credits() {
        let credits = read(&json!({
            "roleCredits": [
                { "roleTitle": "Performers", "artists": [
                    { "uri": "spotify:artist:1", "name": "Ida", "subroles": ["vocals", "piano"],
                      "imageUri": "https://i.scdn.co/image/a" },
                    { "name": "" },
                ]},
                { "roleTitle": "Writers", "artists": [] },
            ],
            "sourceNames": ["A Label"],
        }));
        assert_eq!(credits.groups.len(), 1);
        let (title, people) = &credits.groups[0];
        assert_eq!((title.as_str(), people.len()), ("Performers", 1));
        assert_eq!(people[0].roles, "vocals, piano");
        assert_eq!(credits.sources, ["A Label"]);
        assert_eq!(read(&Value::Null), Credits::default());
    }
}
