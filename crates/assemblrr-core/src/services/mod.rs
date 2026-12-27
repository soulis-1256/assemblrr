pub mod bazarr;
pub mod jellyfin;
pub mod prowlarr;
pub mod qbit;
pub mod radarr;
pub mod recyclarr;
pub mod sabnzbd;
pub mod seerr;
pub mod sonarr;
pub mod tmdb;
pub mod traits;

pub use bazarr::{read_bazarr_api_key, ReqwestBazarrClient};
pub use jellyfin::{build_mediabrowser_header, ReqwestJellyfinClient};
pub use prowlarr::ReqwestProwlarrClient;
pub use qbit::{find_corrupted_trackers, write_qbit_preconf, ReqwestQbitClient};
pub use radarr::ReqwestRadarrClient;
pub use recyclarr::{quality_profile_target, sync_recyclarr};
pub use sabnzbd::{
    extract_sabnzbd_api_key, read_sabnzbd_api_key, write_sabnzbd_preconf, ReqwestSabnzbdClient,
    UsenetServerParams,
};
pub use seerr::{
    build_seerr_arr_payload, resolve_seerr_profile, ReqwestSeerrClient, ReqwestSeerrMetadataClient,
};
pub use sonarr::ReqwestSonarrClient;
pub use tmdb::ReqwestTmdbClient;
pub use traits::*;
