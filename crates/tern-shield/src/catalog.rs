use crate::Protection;

/// A remote filter list Tern knows how to fetch. Lists are third-party data downloaded at
/// runtime from their maintainers; they are not bundled with Tern.
#[derive(Debug)]
pub struct ListSource {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub url: &'static str,
    /// Minimum protection level at which this list is enabled.
    pub level: Protection,
}

pub const CATALOG: &[ListSource] = &[
    ListSource {
        id: "easylist",
        name: "EasyList",
        description: "The primary community list for advertising.",
        url: "https://easylist.to/easylist/easylist.txt",
        level: Protection::Standard,
    },
    ListSource {
        id: "easyprivacy",
        name: "EasyPrivacy",
        description: "Tracking scripts, beacons and analytics.",
        url: "https://easylist.to/easylist/easyprivacy.txt",
        level: Protection::Standard,
    },
    ListSource {
        id: "peter-lowe",
        name: "Peter Lowe's Ad and tracking server list",
        description: "A compact host list of ad and tracking servers.",
        url: "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=adblockplus&showintro=0&mimetype=plaintext",
        level: Protection::Standard,
    },
    ListSource {
        id: "fanboy-annoyance",
        name: "Fanboy's Annoyance List",
        description: "Social widgets, newsletter pop-ups and in-page annoyances.",
        url: "https://secure.fanboy.co.nz/fanboy-annoyance.txt",
        level: Protection::Aggressive,
    },
    ListSource {
        id: "easylist-cookie",
        name: "EasyList Cookie",
        description: "Cookie-consent banners and overlays.",
        url: "https://secure.fanboy.co.nz/fanboy-cookiemonster.txt",
        level: Protection::Aggressive,
    },
];
