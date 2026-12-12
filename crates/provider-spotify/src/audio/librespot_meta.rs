//! librespot (spclient) track metadata mapped onto the Web API model, for
//! `fetch` when the Web API rate limits the shared librespot client id.

use crate::model::{Album, Artist, ExternalIds, Image, Track};
use librespot_metadata::external_id::ExternalIds as LsExternalIds;
use librespot_metadata::image::Images;

fn artists(list: &librespot_metadata::artist::Artists) -> Vec<Artist> {
    list.0
        .iter()
        .map(|a| Artist {
            id: a.id.to_id().ok(),
            name: a.name.clone(),
            ..Artist::default()
        })
        .collect()
}

fn external(ids: &LsExternalIds, kind: &str) -> Option<String> {
    ids.0
        .iter()
        .find(|x| x.external_type.eq_ignore_ascii_case(kind))
        .map(|x| x.id.clone())
        .filter(|v| !v.is_empty())
}

fn images(covers: &Images) -> Option<Vec<Image>> {
    let out: Vec<Image> = covers
        .0
        .iter()
        .filter_map(|i| {
            Some(Image {
                url: format!("https://i.scdn.co/image/{}", i.id.to_base16().ok()?),
                width: u32::try_from(i.width).ok(),
            })
        })
        .collect();
    (!out.is_empty()).then_some(out)
}

pub(super) fn to_model(id: &str, t: &librespot_metadata::Track) -> Track {
    let a = &t.album;
    let year = a.date.year();
    let album = Album {
        id: a.id.to_id().ok(),
        name: a.name.clone(),
        artists: artists(&a.artists),
        images: images(&a.covers).or_else(|| images(&a.cover_group)),
        release_date: (year > 1900).then(|| format!("{year:04}")),
        release_date_precision: (year > 1900).then(|| "year".to_owned()),
        label: Some(a.label.clone()).filter(|l| !l.is_empty()),
        external_ids: Some(ExternalIds {
            isrc: None,
            upc: external(&a.external_ids, "upc"),
        }),
        ..Album::default()
    };
    Track {
        id: Some(id.to_owned()),
        kind: Some("track".to_owned()),
        name: t.name.clone(),
        artists: artists(&t.artists),
        album: Some(album),
        duration_ms: u64::try_from(t.duration).ok().filter(|d| *d > 0),
        explicit: Some(t.is_explicit),
        track_number: u32::try_from(t.number).ok().filter(|n| *n > 0),
        disc_number: u32::try_from(t.disc_number).ok().filter(|n| *n > 0),
        external_ids: Some(ExternalIds {
            isrc: external(&t.external_ids, "isrc"),
            upc: None,
        }),
        ..Track::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use librespot_metadata::external_id::ExternalId;

    #[test]
    fn isrc_and_upc_come_from_typed_external_ids() {
        let id = |t: &str, v: &str| ExternalId {
            external_type: t.to_owned(),
            id: v.to_owned(),
        };
        let ids = LsExternalIds(vec![id("upc", "0001"), id("ISRC", "QZSYN2600001")]);
        assert_eq!(external(&ids, "isrc").as_deref(), Some("QZSYN2600001"));
        assert_eq!(external(&ids, "upc").as_deref(), Some("0001"));
        assert_eq!(external(&LsExternalIds(vec![id("isrc", "")]), "isrc"), None);
    }
}
