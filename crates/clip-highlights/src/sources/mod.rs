mod gsi;
mod league;
mod minecraft;
mod roblox;
mod rocket;

use std::time::Duration;

use clip_core::Result;

pub use crate::burst::Moment;
use crate::{Game, Places};

/// One game being followed.
pub trait Source: Send {
    /// Adds what happened since the last call. Must come back quickly, also when the game does not answer.
    fn poll(&mut self, out: &mut Vec<Moment>);

    fn every(&self) -> Duration {
        Duration::from_secs(1)
    }
}

pub fn open(game: Game, places: &Places) -> Result<Box<dyn Source>> {
    Ok(match game {
        Game::CounterStrike2 => Box::new(gsi::Gsi::open(places, game, Box::new(gsi::CounterStrike::default()))?),
        Game::Dota2 => Box::new(gsi::Gsi::open(places, game, Box::new(gsi::Dota::default()))?),
        Game::LeagueOfLegends => Box::new(league::open()?),
        Game::RocketLeague => Box::new(rocket::Rocket::open(places)),
        Game::Minecraft => Box::new(minecraft::Minecraft::new(places)),
        Game::Roblox => Box::new(roblox::Roblox::new(places)),
    })
}
