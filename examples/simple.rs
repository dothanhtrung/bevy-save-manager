use std::time::Duration;

use bevy::time::common_conditions::{on_timer, once_after_delay};
use bevy::{
    color::palettes::tailwind::RED_900,
    prelude::*,
};
use bevy_save_manager::save::{
    EncryptSave, GameSavePlugin, LoadGameSaveFinished, LoadRecent, QuickSave, SaveGameFinished,
};
use serde::{
    Deserialize,
    Serialize,
};

fn main() {
    App::new()
        .add_plugins(DefaultPlugins)
        // Add the plugin
        .add_plugins(GameSavePlugin::<SaveData>::default())
        .add_systems(Startup, setup)
        .add_systems(Update, log)
        // Make sure the setting is finished. You should listen on the event `GameSettingLoaded`
        .add_systems(Update, load_recent_save.run_if(once_after_delay(Duration::from_secs(3))))
        // save every 3 seconds
        .add_systems(Update, quick_save.run_if(on_timer(Duration::from_secs(10))))
        .add_systems(Update, game_process.run_if(on_timer(Duration::from_millis(66))))
        .run();
}

#[derive(Resource, Default, Serialize, Deserialize)]
struct SaveData {
    pos: Vec3,
}

impl EncryptSave for SaveData {}

fn load_recent_save(mut load_request: MessageWriter<LoadRecent>) {
    load_request.write(LoadRecent);
}

fn setup(mut commands: Commands, saved_data: Res<SaveData>) {
    commands.spawn(Camera2d);
    commands.spawn((
        Sprite::from_color(RED_900, Vec2::new(64., 64.)),
        Transform::from_translation(saved_data.pos),
    ));
}

fn quick_save(mut save_request: MessageWriter<QuickSave>) {
    save_request.write(QuickSave);
}

fn game_process(mut query: Query<&mut Transform, With<Sprite>>) {
    for mut transform in query.iter_mut() {
        transform.translation.x = ((transform.translation.x as i32 + 10) % 320) as f32;
    }
}

fn log(mut load_finished: MessageReader<LoadGameSaveFinished>, mut save_finished: MessageReader<SaveGameFinished>) {
    for msg in load_finished.read() {
        if let Err(e) = &msg.ret {
            error!("Failed to load game id {}: {}", msg.save_id, e);
        } else {
            info!("Finish loading");
        }
    }

    for msg in save_finished.read() {
        if let Err(e) = &msg.ret {
            error!("Failed to save game id {}: {}", msg.save_id, e);
        } else {
            info!("Finish saving");
        }
    }
}