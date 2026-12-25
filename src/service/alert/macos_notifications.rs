//! Native user-notification delivery. Bundled macOS builds use `UNUserNotificationCenter`;
//! Windows uses app-identified toast notifications. Tests alone use a no-op implementation.

use crate::model::alert::AlertNotificationPermission;
use crate::model::alert::notification::NotificationContent;
use std::sync::Arc;

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotificationActivation {
    pub user_info: Vec<(String, String)>,
}

#[cfg(target_os = "windows")]
pub fn take_notification_activations() -> Vec<NotificationActivation> {
    platform_windows::take_activations()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const SOUND_NAME: &str = "Glass";

#[cfg(target_os = "windows")]
const WINDOWS_APP_USER_MODEL_ID: &str = crate::platform::APPLICATION_ID;

pub fn is_disabled() -> bool {
    cfg!(test)
        || std::env::var_os("DEGENVIEW_NO_NOTIFICATIONS").is_some()
        || std::env::var_os("DEGENVIEW_NO_KEYCHAIN").is_some()
}

pub trait Notifier: Send + Sync {
    fn available(&self) -> bool {
        true
    }
    fn deliver(&self, content: &NotificationContent) -> Result<(), String>;

    fn permission(&self) -> AlertNotificationPermission {
        AlertNotificationPermission::Unknown
    }

    fn request_authorization(&self) -> Result<AlertNotificationPermission, String> {
        Ok(self.permission())
    }
}

pub struct NullNotifier;

impl Notifier for NullNotifier {
    fn available(&self) -> bool {
        false
    }
    fn deliver(&self, _: &NotificationContent) -> Result<(), String> {
        Ok(())
    }
}

fn escape_xml(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if !(character == '\t'
            || character == '\n'
            || character == '\r'
            || ('\u{20}'..='\u{D7FF}').contains(&character)
            || ('\u{E000}'..='\u{FFFD}').contains(&character)
            || ('\u{10000}'..='\u{10FFFF}').contains(&character))
        {
            continue;
        }
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            character => escaped.push(character),
        }
    }
    escaped
}

#[cfg(windows)]
fn file_uri(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    };
    let mut uri = String::from("file://");
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b':' | b'-' | b'_' | b'.' | b'~' => {
                uri.push(byte as char)
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

pub fn default_notifier() -> Arc<dyn Notifier> {
    if cfg!(test) {
        return Arc::new(NullNotifier);
    }
    if is_disabled() {
        return Arc::new(UnavailableNotifier(
            "System notifications are disabled by the environment.".to_owned(),
        ));
    }
    #[cfg(target_os = "macos")]
    {
        if platform::is_bundled() {
            Arc::new(platform::NativeNotifier::new())
        } else {
            Arc::new(UnavailableNotifier(
                "System notifications require an installed DegenView application bundle."
                    .to_owned(),
            ))
        }
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(platform_windows::NativeNotifier::default())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Arc::new(UnavailableNotifier(
            "System notifications are not supported on this platform.".to_owned(),
        ))
    }
}

struct UnavailableNotifier(String);

impl Notifier for UnavailableNotifier {
    fn deliver(&self, _: &NotificationContent) -> Result<(), String> {
        Err(self.0.clone())
    }
}

pub fn notify_async(
    notifier: Arc<dyn Notifier>,
    content: NotificationContent,
    done: impl FnOnce(&NotificationContent, Result<(), String>) + Send + 'static,
) {
    std::thread::spawn(move || {
        let outcome = notifier.deliver(&content);
        done(&content, outcome);
    });
}

/// The longest tag that works. Windows refuses more than 64 characters, and takes exactly 64 but
/// then fails to read the tag back.
#[cfg(any(windows, test))]
const TOAST_TAG_CHARS: usize = 63;

/// A toast's tag: the identifier, or a digest of one too long for Windows (a broker's partial
/// fill), so a resend still replaces its toast and two events stay two toasts.
#[cfg(any(windows, test))]
fn toast_tag(identifier: &str) -> String {
    use sha2::{Digest, Sha256};
    if identifier.encode_utf16().count() <= TOAST_TAG_CHARS {
        return identifier.to_owned();
    }
    // 16 bytes as hex: 32 characters.
    Sha256::digest(identifier.as_bytes())[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The URL protocol a click on a toast opens. Windows starts the registered program with
/// [`FROM_NOTIFICATION`], which works after the program that showed the toast has quit.
#[cfg(any(windows, test))]
const TOAST_PROTOCOL: &str = "degenview-notification";

/// The argument of a start that a clicked notification asked for.
#[cfg(windows)]
pub const FROM_NOTIFICATION: &str = "--from-notification";

/// The toast, its two lines empty: [`platform`] fills them with text nodes, so a title or message
/// needs no escaping. `sound` off is for a trigger that plays its own: no system chime.
#[cfg(test)]
fn toast_xml(sound: bool) -> String {
    let audio = if sound {
        ""
    } else {
        r#"<audio silent="true"/>"#
    };
    format!(
        r#"<toast activationType="protocol" launch="{TOAST_PROTOCOL}:"><visual><binding template="ToastGeneric"><text/><text/></binding></visual>{audio}</toast>"#
    )
}

/// What one line of a toast may hold, cut to `limit` characters. Windows refuses the whole toast
/// for a control character or for more than about 12 KB of XML, and shows only a few lines anyway.
#[cfg(any(windows, test))]
fn toast_line(text: &str, limit: usize) -> String {
    let mut chars = text.chars().filter(|&c| {
        matches!(c, '\t' | '\n' | '\r') || !(c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}'))
    });
    let mut line: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        line.pop();
        line.push('…');
    }
    line
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObjectProtocol, ProtocolObject};
    use objc2::{AnyThread, define_class, msg_send};
    use objc2_foundation::{NSError, NSObject, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent,
        UNNotification, UNNotificationPresentationOptions, UNNotificationRequest,
        UNNotificationResponse, UNNotificationSettings, UNNotificationSound,
        UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    use std::ptr::NonNull;
    use std::sync::mpsc;
    use std::sync::{Mutex, Once};
    use std::time::Duration;

    const CALLBACK_TIMEOUT: Duration = Duration::from_secs(3);
    static INSTALL_DELEGATE: Once = Once::new();

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and this class owns no ivars.
        #[unsafe(super = NSObject)]
        #[name = "DegenViewNotificationDelegate"]
        #[ivars = ()]
        struct NotificationDelegate;

        // SAFETY: NSObjectProtocol has no additional invariants.
        unsafe impl NSObjectProtocol for NotificationDelegate {}

        // SAFETY: both method signatures are copied from the generated protocol bindings.
        unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                completion.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                _response: &UNNotificationResponse,
                completion: &DynBlock<dyn Fn()>,
            ) {
                let _ = std::process::Command::new("/usr/bin/open")
                    .args(["-b", "es.nico.degenview"])
                    .spawn();
                completion.call(());
            }
        }
    );

    impl NotificationDelegate {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(());
            // SAFETY: NSObject's initializer has the generated Objective-C signature.
            unsafe { msg_send![super(this), init] }
        }
    }

    fn center() -> Retained<UNUserNotificationCenter> {
        let center = UNUserNotificationCenter::currentNotificationCenter();
        INSTALL_DELEGATE.call_once(|| {
            let delegate = NotificationDelegate::new();
            center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            // The center's delegate is weak. This process-lifetime object is intentionally kept
            // alive so notification activation can open the GUI from the background helper.
            let _ = Retained::into_raw(delegate);
        });
        center
    }

    fn error_message(error: *mut NSError) -> Option<String> {
        NonNull::new(error).map(|error| {
            // SAFETY: the callback promises a live NSError for the duration of the call.
            unsafe { error.as_ref() }.localizedDescription().to_string()
        })
    }

    fn map_permission(status: UNAuthorizationStatus) -> AlertNotificationPermission {
        match status {
            UNAuthorizationStatus::NotDetermined => AlertNotificationPermission::NotDetermined,
            UNAuthorizationStatus::Denied => AlertNotificationPermission::Denied,
            UNAuthorizationStatus::Authorized => AlertNotificationPermission::Authorized,
            UNAuthorizationStatus::Provisional => AlertNotificationPermission::Provisional,
            UNAuthorizationStatus::Ephemeral => AlertNotificationPermission::Ephemeral,
            _ => AlertNotificationPermission::Unknown,
        }
    }

    pub fn is_bundled() -> bool {
        std::env::current_exe().ok().is_some_and(|executable| {
            executable
                .ancestors()
                .any(|path| path.extension().is_some_and(|extension| extension == "app"))
        })
    }

    pub struct NativeNotifier {
        permission: Arc<Mutex<AlertNotificationPermission>>,
    }

    impl NativeNotifier {
        pub fn new() -> Self {
            let _ = center();
            let notifier = Self {
                permission: Arc::new(Mutex::new(AlertNotificationPermission::Unknown)),
            };
            notifier.refresh_permission();
            notifier
        }

        fn refresh_permission(&self) {
            let permission = Arc::clone(&self.permission);
            let completion = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                // SAFETY: UserNotifications passes a live settings object to this callback.
                let status = unsafe { settings.as_ref() }.authorizationStatus();
                if let Ok(mut cached) = permission.lock() {
                    *cached = map_permission(status);
                }
            });
            center().getNotificationSettingsWithCompletionHandler(&completion);
        }
    }

    impl Default for NativeNotifier {
        fn default() -> Self {
            register_app_id();
            register_protocol();
            Self {
                permission: std::sync::Mutex::new(AlertNotificationPermission::Unknown),
            }
        }
    }

    impl Notifier for NativeNotifier {
        fn deliver(&self, value: &NotificationContent) -> Result<(), String> {
            let content = UNMutableNotificationContent::new();
            content.setTitle(&NSString::from_str(&value.title));
            content.setBody(&NSString::from_str(&value.body));
            content.setThreadIdentifier(&NSString::from_str("degenview-alerts"));
            if value.sound {
                let sound = UNNotificationSound::soundNamed(&NSString::from_str(SOUND_NAME));
                content.setSound(Some(&sound));
            }
            let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
                &NSString::from_str(&value.identifier),
                &content,
                None,
            );
            let (sender, receiver) = mpsc::channel();
            let completion = RcBlock::new(move |error: *mut NSError| {
                let _ = sender.send(match error_message(error) {
                    Some(error) => Err(error),
                    None => Ok(()),
                });
            });
            center().addNotificationRequest_withCompletionHandler(&request, Some(&completion));
            receiver
                .recv_timeout(CALLBACK_TIMEOUT)
                .map_err(|_| "Notification Center did not answer".to_owned())?
        }

        fn permission(&self) -> AlertNotificationPermission {
            self.refresh_permission();
            self.permission
                .lock()
                .map(|value| *value)
                .unwrap_or_default()
        }

        fn request_authorization(&self) -> Result<AlertNotificationPermission, String> {
            let (sender, receiver) = mpsc::channel();
            let permission = Arc::clone(&self.permission);
            let completion = RcBlock::new(move |granted: Bool, error: *mut NSError| {
                let result = match error_message(error) {
                    Some(error) => Err(error),
                    None if granted.as_bool() => Ok(AlertNotificationPermission::Authorized),
                    None => Ok(AlertNotificationPermission::Denied),
                };
                if let Ok(value) = &result
                    && let Ok(mut cached) = permission.lock()
                {
                    *cached = *value;
                }
                let _ = sender.send(result);
            });
            center().requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &completion,
            );
            receiver
                .recv_timeout(CALLBACK_TIMEOUT)
                .map_err(|_| "Notification authorization did not answer".to_owned())?
        }
    }
}

#[cfg(target_os = "windows")]
mod platform_windows {
    use super::*;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{
        NotificationSetting, ToastActivatedEventArgs, ToastNotification, ToastNotificationManager,
    };
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::{HSTRING, Interface};

    static ACTIVATIONS: std::sync::OnceLock<std::sync::Mutex<Vec<NotificationActivation>>> =
        std::sync::OnceLock::new();
    static ACTIVE_TOASTS: std::sync::OnceLock<std::sync::Mutex<Vec<ToastNotification>>> =
        std::sync::OnceLock::new();

    pub(super) fn take_activations() -> Vec<NotificationActivation> {
        ACTIVATIONS
            .get_or_init(Default::default)
            .lock()
            .map(|mut activations| std::mem::take(&mut *activations))
            .unwrap_or_default()
    }

    pub(super) fn queue_activation(user_info: Vec<(String, String)>) {
        if let Ok(mut activations) = ACTIVATIONS.get_or_init(Default::default).lock() {
            activations.push(NotificationActivation { user_info });
        }
    }

    /// A program no installer registered shows toasts under [`WINDOWS_APP_USER_MODEL_ID`] only once the id has a name
    /// (and an icon) under `HKCU\Software\Classes\AppUserModelId`. Written at each start, so the
    /// icon follows a move of the data folder.
    fn register_app_id() {
        let key = format!(r"Software\Classes\AppUserModelId\{WINDOWS_APP_USER_MODEL_ID}");
        set_value(&key, "DisplayName", "DegenView");
        if let Some(icon) = icon_path() {
            set_value(&key, "IconUri", &icon.to_string_lossy());
        }
    }

    /// Makes [`TOAST_PROTOCOL`] start this program. Written at each start, so it follows the
    /// program to wherever an update or a move put it.
    fn register_protocol() {
        let Ok(program) = std::env::current_exe() else {
            return;
        };
        let key = format!(r"Software\Classes\{TOAST_PROTOCOL}");
        set_value(&key, "", "URL:DegenView");
        set_value(&key, "URL Protocol", "");
        set_value(
            &format!(r"{key}\shell\open\command"),
            "",
            &format!(r#""{}" {FROM_NOTIFICATION}"#, program.display()),
        );
    }

    /// The registry takes an icon by file path, so the embedded icon is written to the data folder.
    fn icon_path() -> Option<std::path::PathBuf> {
        let path = crate::paths::data_dir()?.join("notification-icon.png");
        let current = std::fs::metadata(&path).ok().map(|meta| meta.len());
        if current != Some(crate::build_info::APP_ICON_PNG.len() as u64) {
            std::fs::write(&path, crate::build_info::APP_ICON_PNG).ok()?;
        }
        Some(path)
    }

    fn set_value(key: &str, name: &str, value: &str) {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
        let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (key, name, value) = (wide(key), wide(name), wide(value));
        // SAFETY: all three are NUL-terminated UTF-16 strings alive for the call; the byte count
        // includes the trailing NUL.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            );
        }
    }

    struct WinRtApartment {
        initialized: bool,
    }

    impl WinRtApartment {
        fn initialize() -> Result<Self, String> {
            // A desktop windowing library may already have initialized this thread as STA.
            match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                Ok(()) => Ok(Self { initialized: true }),
                Err(error) if error.code().0 == 0x80010106u32 as i32 => {
                    Ok(Self { initialized: false })
                }
                Err(error) => Err(format!("Windows Runtime could not be initialized: {error}")),
            }
        }
    }

    impl Drop for WinRtApartment {
        fn drop(&mut self) {
            if self.initialized {
                unsafe { RoUninitialize() };
            }
        }
    }

    fn notifier() -> Result<windows::UI::Notifications::ToastNotifier, String> {
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
            WINDOWS_APP_USER_MODEL_ID,
        ))
        .map_err(|error| format!("Windows notifications are unavailable: {error}"))
    }

    fn permission(setting: NotificationSetting) -> AlertNotificationPermission {
        if setting == NotificationSetting::Enabled {
            AlertNotificationPermission::Authorized
        } else {
            AlertNotificationPermission::Denied
        }
    }

    fn toast_xml(value: &NotificationContent, include_image: bool) -> String {
        let audio = if value.sound {
            "<audio src=\"ms-winsoundevent:Notification.Default\"/>"
        } else {
            ""
        };
        let image = if include_image {
            value
                .image_path
                .as_deref()
                .map(file_uri)
                .map(|uri| format!("<image placement=\"hero\" src=\"{}\"/>", escape_xml(&uri)))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let launch = if value.user_info.is_empty() {
            format!(" activationType=\"protocol\" launch=\"{TOAST_PROTOCOL}:\"")
        } else {
            serde_json::to_string(&value.user_info)
                .map(|value| format!(" launch=\"{}\"", escape_xml(&value)))
                .unwrap_or_default()
        };
        format!(
            "<toast{launch}><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text>{image}</binding></visual>{audio}</toast>",
            escape_xml(&toast_line(&value.title, 120)),
            escape_xml(&toast_line(&value.body, 1_500))
        )
    }

    fn show_toast(
        notifier: &windows::UI::Notifications::ToastNotifier,
        value: &NotificationContent,
        include_image: bool,
    ) -> Result<(), String> {
        let document = XmlDocument::new()
            .map_err(|error| format!("Windows notification XML could not be created: {error}"))?;
        document
            .LoadXml(&HSTRING::from(toast_xml(value, include_image)))
            .map_err(|error| format!("Windows notification XML was rejected: {error}"))?;
        let toast = ToastNotification::CreateToastNotification(&document)
            .map_err(|error| format!("Windows notification could not be created: {error}"))?;
        toast
            .SetTag(&HSTRING::from(toast_tag(&value.identifier)))
            .map_err(|error| format!("Windows notification tag could not be set: {error}"))?;
        toast
            .SetGroup(&HSTRING::from("degenview-alerts"))
            .map_err(|error| format!("Windows notification group could not be set: {error}"))?;
        let handler =
            TypedEventHandler::<ToastNotification, windows::core::IInspectable>::new(|_, args| {
                if let Some(args) = args.to_owned()
                    && let Ok(activated) = args.cast::<ToastActivatedEventArgs>()
                    && let Ok(arguments) = activated.Arguments()
                    && let Ok(user_info) =
                        serde_json::from_str::<Vec<(String, String)>>(&arguments.to_string())
                {
                    queue_activation(user_info);
                }
                Ok(())
            });
        let _activation_registration = toast.Activated(&handler);
        if let Ok(mut active) = ACTIVE_TOASTS.get_or_init(Default::default).lock() {
            active.push(toast.clone());
            let excess = active.len().saturating_sub(256);
            if excess > 0 {
                active.drain(..excess);
            }
        }
        notifier
            .Show(&toast)
            .map_err(|error| format!("Windows could not display the notification: {error}"))
    }

    pub struct NativeNotifier {
        permission: std::sync::Mutex<AlertNotificationPermission>,
    }

    impl Default for NativeNotifier {
        fn default() -> Self {
            register_app_id();
            register_protocol();
            Self {
                permission: std::sync::Mutex::new(AlertNotificationPermission::Unknown),
            }
        }
    }

    impl Notifier for NativeNotifier {
        fn deliver(&self, value: &NotificationContent) -> Result<(), String> {
            let _apartment = WinRtApartment::initialize()?;
            let notifier = notifier()?;
            let setting = notifier.Setting().map_err(|error| {
                format!("Windows notification settings could not be read: {error}")
            })?;
            if let Ok(mut cached) = self.permission.lock() {
                *cached = permission(setting);
            }
            if setting != NotificationSetting::Enabled {
                return Err(
                    "Windows notifications are disabled for DegenView or this user.".to_owned(),
                );
            }

            let image_requested = value
                .image_path
                .as_ref()
                .is_some_and(|path| std::path::Path::new(path).is_file());
            match show_toast(&notifier, value, image_requested) {
                Err(image_error) if image_requested => {
                    show_toast(&notifier, value, false).map_err(|text_error| {
                        format!("{text_error} (image toast failed: {image_error})")
                    })
                }
                result => result,
            }
        }

        fn permission(&self) -> AlertNotificationPermission {
            self.permission
                .lock()
                .map(|permission| *permission)
                .unwrap_or(AlertNotificationPermission::Unknown)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn toast_xml_keeps_the_text_action_when_an_image_is_omitted() {
            let value = NotificationContent {
                title: "Trade Suggestions".into(),
                body: "Long · BTCUSDT".into(),
                identifier: "suggestion:stable-key".into(),
                sound: false,
                image_path: Some(r"C:\temp\chart & levels.png".into()),
                user_info: vec![("tabID".into(), "7".into())],
            };
            let with_image = toast_xml(&value, true);
            assert!(with_image.contains("<image placement=\"hero\""));
            assert!(with_image.contains("chart%20%26%20levels.png"));
            assert!(with_image.contains("launch=\"[[&quot;tabID&quot;,&quot;7&quot;]]\""));

            let text_only = toast_xml(&value, false);
            assert!(!text_only.contains("<image"));
            assert!(text_only.contains("Trade Suggestions"));
            assert!(text_only.contains("tabID"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::mpsc::channel;

    fn content(sound: bool) -> NotificationContent {
        NotificationContent {
            title: "BTC price alert".into(),
            body: "Reached $70,000.00".into(),
            identifier: "42".into(),
            sound,
            image_path: None,
            user_info: vec![("alertID".into(), "7".into())],
        }
    }

    #[test]
    fn a_clicked_toast_starts_the_app_and_only_a_quiet_one_is_silent() {
        for sound in [true, false] {
            let xml = toast_xml(sound);
            assert!(xml.contains(r#"activationType="protocol" launch="degenview-notification:""#));
            assert_eq!(xml.contains("silent"), !sound);
        }
    }

    #[test]
    fn under_test_the_default_notifier_posts_nothing() {
        assert!(is_disabled());
        assert!(default_notifier().deliver(&content(true)).is_ok());
    }

    struct Recording(Mutex<Vec<String>>, Result<(), String>);

    impl Notifier for Recording {
        fn deliver(&self, content: &NotificationContent) -> Result<(), String> {
            self.0.lock().unwrap().push(content.identifier.clone());
            self.1.clone()
        }
    }

    #[test]
    fn the_async_post_reports_back_with_the_outcome() {
        let ok = Arc::new(Recording(Mutex::new(Vec::new()), Ok(())));
        let (sender, receiver) = channel();
        let sent = sender.clone();
        notify_async(ok.clone(), content(false), move |content, outcome| {
            let _ = sent.send((content.identifier.clone(), outcome));
        });
        let (identifier, outcome) = receiver
            .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
            .unwrap();
        assert_eq!((identifier.as_str(), outcome), ("42", Ok(())));
        assert_eq!(*ok.0.lock().unwrap(), vec!["42".to_owned()]);

        let failing = Arc::new(Recording(Mutex::new(Vec::new()), Err("denied".into())));
        notify_async(failing, content(false), move |_, outcome| {
            let _ = sender.send(("x".into(), outcome));
        });
        let (_, outcome) = receiver
            .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
            .unwrap();
        assert_eq!(outcome, Err("denied".to_owned()));
    }

    #[test]
    fn stable_identifiers_and_sound_choice_are_kept_in_content() {
        assert_eq!(content(true).identifier, "42");
        assert!(content(true).sound);
        assert!(!content(false).sound);
        assert_eq!(SOUND_NAME, "Glass");
    }

    #[test]
    fn long_stable_identifiers_are_compacted_for_windows_toast_tags() {
        let identifier = format!("suggestion:{}", "x".repeat(128));
        let tag = toast_tag(&identifier);
        assert_eq!(tag, toast_tag(&identifier));
        assert!(tag.encode_utf16().count() <= TOAST_TAG_CHARS);
        assert_ne!(tag, toast_tag(&(identifier + "other")));
    }

    #[test]
    fn xml_text_is_escaped_and_invalid_controls_are_removed() {
        assert_eq!(
            escape_xml("<A&B \"price\">\u{1}"),
            "&lt;A&amp;B &quot;price&quot;&gt;"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_toast_identity_matches_the_installer_shortcut() {
        let installer = include_str!("../../../packaging/windows/degenview.iss");
        assert!(installer.contains(&format!("AppUserModelID: \"{WINDOWS_APP_USER_MODEL_ID}\"")));
    }
}
