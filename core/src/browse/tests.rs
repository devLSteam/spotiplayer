use super::*;

fn items(uris: &[&str]) -> Vec<Item> {
    uris.iter().map(|uri| item(uri)).collect()
}

/// Does to a list what Spotify does.
pub(crate) fn apply(mut list: Vec<Item>, ops: &[Op]) -> Vec<String> {
    for op in ops {
        match op.kind() {
            op::Kind::REM => {
                let gone = list.remove(op.rem.from_index() as usize);
                assert_eq!(gone.uri(), op.rem.items[0].uri());
            }
            op::Kind::ADD if op.add.add_last() => list.extend(op.add.items.clone()),
            op::Kind::ADD => {
                let at = op.add.from_index() as usize;
                list.splice(at..at, op.add.items.clone());
            }
            _ => {}
        }
    }
    list.iter().map(|item| item.uri().to_string()).collect()
}

#[test]
fn edits_playlists() {
    let list = items(&["a", "b", "c", "b"]);
    let after = |edit: Edit| apply(list.clone(), &ops(&list, &edit).unwrap()).concat();
    assert_eq!(after(Edit::Add(vec!["d".into(), "e".into()])), "abcbde");
    assert_eq!(after(Edit::Remove(3, "b".into())), "abc");
    let moved = |from, to, uri: &str| {
        after(Edit::Move {
            from,
            to,
            uri: uri.into(),
        })
    };
    assert_eq!(moved(0, 2, "a"), "bcab");
    assert_eq!(moved(2, 0, "c"), "cabb");
    assert_eq!(moved(1, 1, "b"), "abcb");
    assert_eq!(moved(0, 99, "a"), "bcba");
    // Changed elsewhere: the nearest one counts.
    assert_eq!(after(Edit::Remove(0, "c".into())), "abb");
    assert!(ops(&list, &Edit::Remove(0, "x".into())).is_err());
    let unique: HashSet<&str> = list.iter().map(|item| item.uri()).collect();
    assert!(unique.len() < list.len());
    let tidy = ops(&list, &Edit::Tidy).unwrap();
    let mut rest = apply(list.clone(), &tidy);
    assert_eq!(rest[0], list[0].uri());
    assert_eq!(rest.len(), unique.len());
    rest.sort();
    rest.dedup();
    assert_eq!(rest.len(), unique.len());

    let picture = ops(&list, &Edit::Picture(vec![7; 20])).unwrap();
    let changed = &picture[0].update_list_attributes.new_attributes.values;
    assert_eq!(changed.picture(), [7; 20]);
    assert!(changed.name.is_none());

    let rename = ops(&list, &Edit::Rename("New".into())).unwrap();
    let state = &rename[0].update_list_attributes.new_attributes;
    assert_eq!(state.values.name(), "New");
    assert!(rename[0].write_to_bytes().is_ok());
}

#[test]
fn finds_artists_and_albums_in_the_tracks() {
    let link = |uri: &str, name: &str| Link {
        uri: uri.into(),
        name: name.into(),
    };
    let track = |artists: &[Link], album: Link| {
        let uri = SpotifyUri::from_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT").unwrap();
        let mut details = Details::sample();
        details.artists = artists.to_vec();
        details.album = Some(album);
        (job(uri), details)
    };
    let (rain, sun) = (link("1", "Rain"), link("2", "Sun"));
    let tracks = [
        track(std::slice::from_ref(&sun), link("a", "Days")),
        track(&[sun.clone(), rain.clone()], link("a", "Days")),
        track(&[sun, link("3", "Moon")], link("b", "Rain Songs")),
    ];
    let (artists, albums) = derive(" rain", &tracks);
    let names =
        |list: &[Entry]| -> Vec<String> { list.iter().map(|entry| entry.title.clone()).collect() };
    assert_eq!(names(&artists), ["Rain", "Sun", "Moon"]);
    assert_eq!(names(&albums), ["Rain Songs", "Days"]);
    assert_eq!(albums[0].kind, Kind::Album);
}

#[test]
fn builds_and_reads_addresses() {
    assert_eq!(
        search_uri(" never  gonna/give "),
        "spotify:search:never+gonna%2Fgive"
    );
    assert_eq!(Kind::of("spotify:show:1"), Some(Kind::Podcast));
    assert_eq!(Kind::of(crate::uri::LIKED_SONGS), Some(Kind::Playlist));
    assert_eq!(Kind::of("spotify:start-group:1:x"), None);
    assert_eq!(set_for("spotify:album:1").unwrap(), "collection");
    assert!(set_for("spotify:user:1").is_err());
    let radio = br#"{"total":1,"mediaItems":[{"uri":"spotify:playlist:37i9"}]}"#;
    assert_eq!(radio_uri(radio).as_deref(), Some("spotify:playlist:37i9"));
    assert_eq!(radio_uri(b"{}"), None);
}

#[test]
fn removes_html() {
    assert_eq!(
        plain("<p>One &amp; <b>two</b></p><p>Three<br/>4 &amp;lt;</p>"),
        "One & two\nThree\n4 &lt;"
    );
}
