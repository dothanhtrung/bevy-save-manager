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
            .add_systems(
                Update,
                (
                    on_load::<T>,
                    on_load_recent,
                    on_save::<T>,
                    on_new_save::<T>,
                    on_quick_save,
                    on_delete,
                )
                    .run_if(on_message::<SaveMessage>),
            );
    }
}

#[derive(Resource, Deref, DerefMut)]
pub struct SaveFileFormat(pub FileFormat);

#[derive(Message, Clone, PartialEq, Eq)]
pub enum SaveMessage {
    QuickSave,
    New(String),
    Save(u32), // TODO: Set save name
    Delete(u32),
    Load(u32),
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
        if msg.path == SaveConfig::DEFAULT_CONF{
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

fn on_load<T>(
    mut messages: MessageReader<SaveMessage>,
    mut save_config: ResMut<SaveConfig>,
    mut load_finished: MessageWriter<LoadGameSaveFinished>,
    channel: Res<IoChannel<T>>,
    file_format: Res<SaveFileFormat>,
    mut message_queue: ResMut<MessageQueue>,
) where
    T: Resource + EncryptSave,
{
    for msg in messages.read() {
        if let SaveMessage::Load(id) = msg {
            if save_config.is_locked {
                message_queue.queue.insert(0, msg.clone());
                continue;
            }

            if let Some(info) = save_config.saves.get(id) {
                let saved_path = save_config.save_dir.join(&info.path);
                save_config.is_locked = true;
                #[cfg(feature = "log")]
                info!("Loading save id {} from {:?}...", id, saved_path);
                T::load_from(&saved_path, &channel.sender, &file_format);
            } else {
                load_finished.write(LoadGameSaveFinished {
                    save_id: *id,
                    ret: Err("Save file does not exist".to_string()),
                });
            }
        }
    }
}

fn on_load_recent(
    save_config: Res<SaveConfig>,
    mut message: MessageReader<SaveMessage>,
    mut message_queue: ResMut<MessageQueue>,
) {
    for msg in message.read() {
        if *msg == SaveMessage::LoadRecent {
            if save_config.is_locked {
                message_queue.queue.insert(0, msg.clone());
                continue;
            }
            message_queue.queue.insert(0, SaveMessage::Load(save_config.last_saved));
        }
    }
}

fn on_new_save<T>(
    mut new_save_msg: MessageReader<SaveMessage>,
    mut rng: Single<&mut WyRand, With<GlobalRng>>,
    mut save_config: ResMut<SaveConfig>,
    mut message_queue: ResMut<MessageQueue>,
    mut setting_changed: MessageWriter<GameSettingChanged>,
    mut play_time_track: ResMut<PlayTimeTrack>,
    channel: Res<IoChannel<T>>,
    data: Res<T>,
    file_format: Res<SaveFileFormat>,
) where
    T: Resource + EncryptSave,
{
    for msg in new_save_msg.read() {
        if let SaveMessage::New(save_name) = msg {
            if save_config.is_locked {
                message_queue.queue.push(msg.clone());
                continue;
            }

            save_config.is_locked = true;
            let file_name = format!("{}.dat", random_string(&mut rng));
            let mut saved_path = save_config.save_dir.join(file_name.as_str());
            if !saved_path.is_absolute() {
                saved_path = get_relative_path().join(saved_path);
            }

            // TODO: Handle max_key == max of u32
            let save_id = if let Some(max_key) = save_config.saves.keys().max() { max_key + 1 } else { 1 };
            data.save_to(saved_path.clone(), &channel, &file_format.0);

            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            save_config.saves.insert(
                save_id,
                SaveInfo {
                    name: save_name.clone(),
                    path: PathBuf::from(file_name),
                    duration: 0,
                    modified_at: now,
                },
            );
            setting_changed.write(GameSettingChanged);
            **play_time_track = now;
        }
    }
}

fn on_save<T>(
    save_data: Res<T>,
    mut save_message: MessageReader<SaveMessage>,
    mut save_config: ResMut<SaveConfig>,
    mut message_queue: ResMut<MessageQueue>,
    channel: Res<IoChannel<T>>,
    file_format: Res<SaveFileFormat>,
) where
    T: Resource + EncryptSave,
{
    for msg in save_message.read() {
        if let SaveMessage::Save(save_id) = msg {
            if save_config.is_locked {
                message_queue.queue.insert(0, msg.clone());
                continue;
            }

            save_config.is_locked = true;
            if let Some(info) = save_config.saves.get(save_id) {
                let saved_path = save_config.save_dir.join(&info.path);
                #[cfg(feature = "log")]
                info!("Saving id {} to {:?}...", save_id, saved_path);
                save_data.save_to(saved_path.clone(), &channel, &file_format.0);
            } else {
                #[cfg(feature = "log")]
                info!("Id {} does not exist. Create new save", save_id);
                message_queue.queue.insert(0, SaveMessage::New(String::new()));
            }
        }
    }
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

fn on_quick_save(
    current_save: Res<CurrentSave>,
    mut read_message: MessageReader<SaveMessage>,
    mut message_queue: ResMut<MessageQueue>,
    save_config: Res<SaveConfig>,
) {
    for msg in read_message.read() {
        if *msg == SaveMessage::QuickSave {
            if save_config.is_locked {
                message_queue.queue.insert(0, msg.clone());
                continue;
            }
            message_queue.queue.insert(0, SaveMessage::Save(current_save.save_id));
        }
    }
}

fn on_delete(
    mut current_save: ResMut<CurrentSave>,
    mut delete_event: MessageReader<SaveMessage>,
    mut save_config: ResMut<SaveConfig>,
    mut setting_changed: MessageWriter<GameSettingChanged>,
    mut message_queue: ResMut<MessageQueue>,
) {
    let mut changed = false;
    for msg in delete_event.read() {
        if let SaveMessage::Delete(save_id) = msg {
            if save_config.is_locked {
                message_queue.queue.insert(0, msg.clone());
                continue;
            }

            save_config.is_locked = true;

            let Some(info) = save_config.saves.remove(save_id) else {
                continue;
            };
            let path = save_config.save_dir.join(&info.path);
            if let Err(_e) = fs::remove_file(&path) {
                #[cfg(feature = "log")]
                error!("Failed to delete save data {}: {}", path.display(), _e);
                continue;
            }
            if current_save.save_id == *save_id {
                current_save.reset();
            }
            if save_config.last_saved == *save_id {
                save_config.last_saved = 0;
            }
            changed = true;

            save_config.is_locked = false;
        }
    }
    if changed {
        setting_changed.write(GameSettingChanged);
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
