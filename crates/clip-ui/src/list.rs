//! Search, filters and order of the clip list.

use std::cmp::Reverse;

use crate::Clip;

/// What the toolbar asks for.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Empty means every game.
    pub game: String,
    pub favourites_only: bool,
    pub automatic_only: bool,
    pub search: String,
    /// Position in the sort menu: newest, oldest, title, largest.
    pub order: i32,
}

pub fn select(all: &[Clip], query: &Query) -> Vec<Clip> {
    let search = query.search.trim().to_lowercase();
    let mut shown: Vec<Clip> = all
        .iter()
        .filter(|c| query.game.is_empty() || c.gioco == query.game.as_str())
        .filter(|c| !query.favourites_only || c.preferita)
        .filter(|c| !query.automatic_only || c.automatica)
        .filter(|c| c.titolo.to_lowercase().contains(&search) || c.gioco.to_lowercase().contains(&search))
        .cloned()
        .collect();
    match query.order {
        1 => shown.sort_by_key(|c| c.id),
        2 => shown.sort_by_key(|c| c.titolo.to_lowercase()),
        3 => shown.sort_by(|a, b| b.mb.total_cmp(&a.mb)),
        _ => shown.sort_by_key(|c| Reverse(c.id)),
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: i32, title: &str, game: &str, mb: f32, favourite: bool) -> Clip {
        Clip { id, titolo: title.into(), gioco: game.into(), mb, preferita: favourite, ..Default::default() }
    }

    fn ids(query: Query) -> Vec<i32> {
        let all = [
            clip(1, "Zona", "Vespera 9", 40.0, false),
            clip(2, "Boss", "Silo Zero", 10.0, true),
            clip(3, "Curva", "Vespera 9", 20.0, true),
        ];
        select(&all, &query).iter().map(|c| c.id).collect()
    }

    #[test]
    fn game_and_favourites_combine() {
        assert_eq!(ids(Query::default()), [3, 2, 1]);
        assert_eq!(ids(Query { game: "Vespera 9".into(), ..Default::default() }), [3, 1]);
        assert_eq!(ids(Query { favourites_only: true, ..Default::default() }), [3, 2]);
        assert_eq!(ids(Query { game: "Vespera 9".into(), favourites_only: true, ..Default::default() }), [3]);
    }

    #[test]
    fn search_ignores_case_and_covers_the_game() {
        assert_eq!(ids(Query { search: " CURVA ".into(), ..Default::default() }), [3]);
        assert_eq!(ids(Query { search: "silo".into(), ..Default::default() }), [2]);
        assert!(ids(Query { search: "xyz".into(), ..Default::default() }).is_empty());
    }

    #[test]
    fn sorts() {
        assert_eq!(ids(Query { order: 1, ..Default::default() }), [1, 2, 3]);
        assert_eq!(ids(Query { order: 2, ..Default::default() }), [2, 3, 1]);
        assert_eq!(ids(Query { order: 3, ..Default::default() }), [1, 3, 2]);
    }
}
