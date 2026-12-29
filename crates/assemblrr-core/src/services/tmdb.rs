pub const TMDB_IMAGE_BASE: &str = "https://image.tmdb.org/t/p";

pub fn tmdb_poster_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w500{p}"))
}

pub fn tmdb_backdrop_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w1280{p}"))
}

pub fn tmdb_still_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w500{p}"))
}

pub fn tmdb_profile_url(path: Option<&str>) -> Option<String> {
    path.filter(|p| !p.is_empty())
        .map(|p| format!("{TMDB_IMAGE_BASE}/w185{p}"))
}

pub(crate) fn parse_year(date_str: Option<&str>) -> Option<u16> {
    let s = date_str?;
    if s.len() >= 4 {
        s[..4].parse::<u16>().ok()
    } else {
        None
    }
}

// TMDB list responses use numeric IDs. The movie and TV lists share a
// namespace, so summaries can expose the same names as detail responses.
pub(crate) fn genre_name(id: u64) -> Option<&'static str> {
    Some(match id {
        12 => "Adventure",
        14 => "Fantasy",
        16 => "Animation",
        18 => "Drama",
        27 => "Horror",
        28 => "Action",
        35 => "Comedy",
        36 => "History",
        37 => "Western",
        53 => "Thriller",
        80 => "Crime",
        99 => "Documentary",
        878 => "Science Fiction",
        9648 => "Mystery",
        10402 => "Music",
        10749 => "Romance",
        10751 => "Family",
        10752 => "War",
        10759 => "Action & Adventure",
        10762 => "Kids",
        10763 => "News",
        10764 => "Reality",
        10765 => "Sci-Fi & Fantasy",
        10766 => "Soap",
        10767 => "Talk",
        10768 => "War & Politics",
        10770 => "TV Movie",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_helpers_format_paths_and_skip_empty() {
        assert_eq!(
            tmdb_poster_url(Some("/abc.jpg")).as_deref(),
            Some("https://image.tmdb.org/t/p/w500/abc.jpg")
        );
        assert_eq!(tmdb_poster_url(Some("")), None);
        assert_eq!(tmdb_backdrop_url(None), None);
        assert_eq!(parse_year(Some("2026-05-14")), Some(2026));
        assert_eq!(parse_year(Some("bad")), None);
        assert_eq!(genre_name(28), Some("Action"));
        assert_eq!(genre_name(10765), Some("Sci-Fi & Fantasy"));
        assert_eq!(genre_name(99999), None);
    }
}
