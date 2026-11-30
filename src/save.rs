use crate::file_format::{
    IoAction,
    IoChannel,
    IoResult,
    bin_file,
    ron_file,
};
use crate::setting::{
    GameSetting,
    GameSettingChanged,
    GameSettingLoaded,
    GameSettingPlugin,
};
use crate::{
    FileFormat,
    get_relative_path,
};
use bevy::app::{
    App,
    Startup,
};
use bevy::ecs::component::Mutable;
#[cfg(feature = "log")]
use bevy::log::{
    error,
    info,
};
use bevy::platform::collections::HashMap;
use bevy::prelude::{
    Commands,
    Deref,
    DerefMut,
    IntoScheduleConfigs,
    Message,
    MessageReader,
    MessageWriter,
    Plugin,
    Res,
    ResMut,
    Resource,
    Single,
    Update,
    With,
    on_message,
};
use bevy::time::common_conditions::on_timer;
use bevy_rand::prelude::{
    EntropyPlugin,
    GlobalRng,
    WyRand,
};
use crossbeam_channel::Sender;
use rand::RngExt;
use serde::{
    Deserialize,
    Serialize,
};
use std::fs;
use std::path::{
    Path,
    PathBuf,
};
use std::time::{
    Duration,
    SystemTime,
};

#[derive(Default)]
pub struct GameSavePlugin<T>
where
    T: Resource + Default + EncryptSave,
{
    _config: Option<T>,
}

impl<T> Plugin for GameSavePlugin<T>
where
    T: Resource<Mutability = Mutable> + Default + EncryptSave,
{
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<EntropyPlugin<WyRand>>() {
            app.add_plugins(EntropyPlugin::<WyRand>::default());
        }

        app.add_plugins(GameSettingPlugin::<SaveConfig>::default())
            .insert_resource(T::default())
            .insert_resource(SaveFileFormat(FileFormat::Bin))
            .insert_resource(CurrentSave::default())
            .insert_resource(PlayTimeTrack(0))
            .insert_resource(MessageQueue::default())
            .add_message::<SaveMessage>()
            .add_message::<LoadGameSaveFinished>()
            .add_message::<SaveGameFinished>()
            .add_systems(Startup, setup_channel::<T>)
            .add_systems(Update, listen_channel::<T>)
            .add_systems(Update, pop_queue.run_if(on_timer(Duration::from_millis(100))))
            .add_systems(Update, wait_for_config_loaded.run_if(on_message::<GameSettingLoaded>))
            .add_systems(Update, recv_save_message::<T>.run_if(on_message::<SaveMessage>));
    }
}

#[derive(Resource, Deref, DerefMut)]
pub struct SaveFileFormat(pub FileFormat);

#[derive(Message, Clone, PartialEq, Eq)]
pub enum SaveMessage {
    /// Save to the current saved game
    QuickSave,
    /// Create new save
    New(String),
    /// Save to a specific saved game
    Save(u32), // TODO: Set saved name
    /// Delete a saved
    Delete(u32),
    /// Load a specific saved
    Load(u32),
    /// Load the last saved game
    LoadRecent,
}

/// Fired when loading from file finished
#[derive(Message)]
pub struct LoadGameSaveFinished {
    pub save_id: u32,
    pub ret: Result<(), String>,
}

/// Fired when saving to file finished
#[derive(Message)]
pub struct SaveGameFinished {
    pub save_id: u32,
    pub ret: Result<(), String>,
}

#[derive(Resource, Default)]
pub struct CurrentSave {
    pub save_id: u32,
    pub duration: u64,
}

impl CurrentSave {
    fn reset(&mut self) {
        self.save_id = 0;
        self.duration = 0;
    }
}

#[derive(Resource, Deref, DerefMut)]
struct PlayTimeTrack(u64);

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct SaveInfo {
    #[serde(default)]
    pub name: String,
    /// Path to save file. Alternative to `save_dir`.
    #[serde(default)]
    pub path: PathBuf,
    /// Play duration in UNIX epoch
    #[serde(default)]
    pub duration: u64,
    /// Modified time in UNIX epoch
    #[serde(default)]
    pub modified_at: u64,
}

#[derive(Resource, Deserialize, Serialize, Clone, Debug)]
pub struct SaveConfig {
    /// Valid save id start from 1
    #[serde(default)]
    pub saves: HashMap<u32, SaveInfo>,
    #[serde(default)]
    pub save_dir: PathBuf,
    #[serde(default)]
    pub last_saved: u32,
    #[serde(default)]
    pub is_locked: bool,
}

impl Default for SaveConfig {
    fn default() -> Self {
        Self {
            saves: HashMap::new(),
            save_dir: PathBuf::from("saves"),
            last_saved: 0,
            is_locked: true,
        }
    }
}

impl GameSetting for SaveConfig {
    const DEFAULT_CONF: &'static str = "saves/save_setting.conf";
}

#[derive(Resource, Default)]
struct MessageQueue {
    queue: Vec<SaveMessage>,
}

fn wait_for_config_loaded(mut save_config: ResMut<SaveConfig>, mut msg: MessageReader<GameSettingLoaded>) {
    for msg in msg.read() {
        if msg.path == SaveConfig::DEFAULT_CONF {
            save_config.is_locked = false;
        }
    }
}

fn pop_queue(mut message_writer: MessageWriter<SaveMessage>, mut message_queue: ResMut<MessageQueue>) {
    if let Some(msg) = message_queue.queue.pop() {
        message_writer.write(msg);
    }
}

fn setup_channel<T>(mut commands: Commands)
where
    T: Serialize + for<'de> Deserialize<'de> + Send + 'static,
{
    let (sender, receiver) = crossbeam_channel::unbounded::<IoResult<T>>();
    commands.insert_resource(IoChannel { sender, receiver });
}

fn recv_save_message<T>(
    mut messages: MessageReader<SaveMessage>,
    mut save_config: ResMut<SaveConfig>,
    mut load_finished: MessageWriter<LoadGameSaveFinished>,
    channel: Res<IoChannel<T>>,
    file_format: Res<SaveFileFormat>,
    mut message_queue: ResMut<MessageQueue>,
    mut setting_changed: MessageWriter<GameSettingChanged>,
    mut play_time_track: ResMut<PlayTimeTrack>,
    save_data: Res<T>,
    mut current_save: ResMut<CurrentSave>,
    mut rng: Single<&mut WyRand, With<GlobalRng>>,
    mut save_finished: MessageWriter<SaveGameFinished>,
) where
    T: Resource + EncryptSave,
{
    for msg in messages.read() {
        if save_config.is_locked {
            message_queue.queue.insert(0, msg.clone());
            continue;
        }

        match msg {
            SaveMessage::Load(id) => {
                load(&mut save_config, *id, &mut load_finished, &channel, &file_format);
            }
            SaveMessage::LoadRecent => {
                let save_id = save_config.last_saved;
                load(&mut save_config, save_id, &mut load_finished, &channel, &file_format);
            }
            SaveMessage::QuickSave => {
                if current_save.save_id != 0 {
                    save(
                        &mut save_config,
                        current_save.save_id,
                        &save_data,
                        &channel,
                        &file_format,
                        &mut save_finished,
                    );
                } else {
                    new(
                        &mut save_config,
                        "",
                        &save_data,
                        &channel,
                        &file_format,
                        &mut setting_changed,
                        &mut play_time_track,
                        &mut rng,
                        &mut save_finished,
                    );
                }
            }
            SaveMessage::Save(save_id) => {
                save(
                    &mut save_config,
                    *save_id,
                    &save_data,
                    &channel,
                    &file_format,
                    &mut save_finished,
                );
            }
            SaveMessage::New(save_name) => {
                new(
                    &mut save_config,
                    save_name,
                    &save_data,
                    &channel,
                    &file_format,
                    &mut setting_changed,
                    &mut play_time_track,
                    &mut rng,
                    &mut save_finished,
                );
            }
            SaveMessage::Delete(save_id) => {
                delete(&mut save_config, *save_id, &mut current_save, &mut setting_changed);
            }
        }
    }
}

fn load<T>(
    save_config: &mut SaveConfig,
    save_id: u32,
    load_finished: &mut MessageWriter<LoadGameSaveFinished>,
    channel: &IoChannel<T>,
    file_format: &SaveFileFormat,
) where
    T: EncryptSave,
{
    if let Some(info) = save_config.saves.get(&save_id) {
        let saved_path = save_config.save_dir.join(&info.path);
        save_config.is_locked = true;
        #[cfg(feature = "log")]
        info!("Loading save id {} from {:?}...", save_id, saved_path);
        T::load_from(&saved_path, &channel.sender, file_format);
    } else {
        load_finished.write(LoadGameSaveFinished {
            save_id,
            ret: Err("Save file does not exist".to_string()),
        });
    }
}

fn save<T>(
    save_config: &mut SaveConfig,
    save_id: u32,
    save_data: &Res<T>,
    channel: &IoChannel<T>,
    file_format: &SaveFileFormat,
    save_finished: &mut MessageWriter<SaveGameFinished>,
) where
    T: Resource + EncryptSave,
{
    save_config.is_locked = true;
    if let Some(info) = save_config.saves.get(&save_id) {
        let saved_path = save_config.save_dir.join(&info.path);
        #[cfg(feature = "log")]
        info!("Saving id {} to {:?}...", save_id, saved_path);
        save_data.save_to(saved_path.clone(), channel, &file_format.0);
    } else {
        #[cfg(feature = "log")]
        error!("Save id {} does not exist", save_id);
        save_finished.write(SaveGameFinished {
            save_id,
            ret: Err("Save game does not exist".to_string()),
        });
        save_config.is_locked = false;
    }
}

fn new<T>(
    save_config: &mut SaveConfig,
    save_name: &str,
    save_data: &Res<T>,
    channel: &IoChannel<T>,
    file_format: &SaveFileFormat,
    setting_changed: &mut MessageWriter<GameSettingChanged>,
    play_time_track: &mut PlayTimeTrack,
    rng: &mut Single<&mut WyRand, With<GlobalRng>>,
    save_finished: &mut MessageWriter<SaveGameFinished>,
) where
    T: Resource + EncryptSave,
{
    save_config.is_locked = true;
    let file_name = format!("{}.dat", random_string(rng));
    let mut saved_path = save_config.save_dir.join(file_name.as_str());
    if !saved_path.is_absolute() {
        saved_path = get_relative_path().join(saved_path);
    }

    let save_id = if let Some(max_key) = save_config.saves.keys().max() {
        if *max_key < u32::MAX {
            max_key + 1
        } else {
            save_finished.write(SaveGameFinished {
                save_id: *max_key,
                ret: Err("Save id reached u32::MAX".to_string()),
            });
            return;
        }
    } else {
        // Save id start from 1
        1
    };
    save_data.save_to(saved_path.clone(), channel, &file_format.0);

    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    save_config.saves.insert(
        save_id,
        SaveInfo {
            name: save_name.to_string(),
            path: PathBuf::from(file_name),
            duration: 0,
            modified_at: now,
        },
    );
    setting_changed.write(GameSettingChanged);
    play_time_track.0 = now;
}

fn delete(
    save_config: &mut SaveConfig,
    save_id: u32,
    current_save: &mut CurrentSave,
    setting_changed: &mut MessageWriter<GameSettingChanged>,
) {
    let Some(info) = save_config.saves.remove(&save_id) else {
        return;
    };
    let path = save_config.save_dir.join(&info.path);
    if let Err(_e) = fs::remove_file(&path) {
        #[cfg(feature = "log")]
        error!("Failed to delete save data {}: {}", path.display(), _e);
        return;
    }
    if current_save.save_id == save_id {
        current_save.reset();
    }
    if save_config.last_saved == save_id {
        save_config.last_saved = 0;
    }

    setting_changed.write(GameSettingChanged);
}

fn listen_channel<T>(
    channel: Res<IoChannel<T>>,
    mut save_data: ResMut<T>,
    mut save_message: MessageWriter<SaveGameFinished>,
    mut load_message: MessageWriter<LoadGameSaveFinished>,
    mut current_save: ResMut<CurrentSave>,
    mut save_config: ResMut<SaveConfig>,
    mut setting_changed: MessageWriter<GameSettingChanged>,
    mut play_time_track: ResMut<PlayTimeTrack>,
) where
    T: Resource<Mutability = Mutable> + EncryptSave,
{
    for msg in channel.receiver.try_iter() {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        match msg.action {
            IoAction::Save(file_path) => {
                save_config.is_locked = false;
                let save_id = find_save_id(&save_config, Path::new(&file_path));
                if save_id == 0 {
                    continue;
                }
                save_config.last_saved = save_id;
                current_save.save_id = save_id;

                match msg.result {
                    Ok(_) => {
                        save_message.write(SaveGameFinished { save_id, ret: Ok(()) });
                    }
                    Err(e) => {
                        save_message.write(SaveGameFinished {
                            save_id,
                            ret: Err(e.to_string()),
                        });
                        continue;
                    }
                }

                if let Some(info) = save_config.saves.get_mut(&save_id) {
                    current_save.duration += now - **play_time_track;
                    info.duration = current_save.duration;
                    info.modified_at = now;
                    **play_time_track = now;
                    setting_changed.write(GameSettingChanged);
                }
            }
            IoAction::Load(file_path) => {
                save_config.is_locked = false;
                let save_id = find_save_id(&save_config, Path::new(&file_path));
                if save_id == 0 {
                    continue;
                }
                match msg.result {
                    Ok(Some(data)) => {
                        *save_data = data;
                        load_message.write(LoadGameSaveFinished { save_id, ret: Ok(()) });
                    }
                    Ok(None) => {
                        load_message.write(LoadGameSaveFinished {
                            save_id,
                            ret: Err("Data is empty".to_string()),
                        });
                        continue;
                    }
                    Err(e) => {
                        load_message.write(LoadGameSaveFinished { save_id, ret: Err(e) });
                        continue;
                    }
                }
                current_save.save_id = save_id;
                if let Some(info) = save_config.saves.get(&save_id) {
                    current_save.duration = info.duration;
                }
                **play_time_track = now;
            }
        }
    }
}

pub trait EncryptSave: Serialize + for<'de> Deserialize<'de> + Send + 'static {
    const ENCR_KEY: &'static str = "";

    fn load_from(config_path: &Path, sender: &Sender<IoResult<Self>>, file_format: &FileFormat) {
        match *file_format {
            FileFormat::Ron => {
                ron_file::load_from(PathBuf::from(config_path), sender.clone());
            }
            FileFormat::Bin => {
                bin_file::load_from(PathBuf::from(config_path), sender.clone(), String::from(Self::ENCR_KEY));
            }
        }
    }

    fn save_to(&self, saved_path: PathBuf, channel: &IoChannel<Self>, file_format: &FileFormat) {
        let sender = channel.sender.clone();
        match *file_format {
            FileFormat::Ron => {
                ron_file::save_to(self, saved_path, sender.clone());
            }
            FileFormat::Bin => {
                bin_file::save_to(self, saved_path, Self::ENCR_KEY, sender.clone());
            }
        }
    }
}

fn random_string(rng: &mut WyRand) -> String {
    const CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const LEN: usize = 12;

    (0..LEN)
        .map(|_| {
            let idx = rng.random_range(0..CHARSET.len());
            CHARSET[idx] as char
        })
        .collect()
}

fn find_save_id(save_config: &SaveConfig, file_path: &Path) -> u32 {
    if file_path.is_empty() {
        return 0;
    }
    for (id, info) in save_config.saves.iter() {
        if file_path.eq(save_config.save_dir.join(&info.path).as_path()) {
            return *id;
        }
    }
    0
}
