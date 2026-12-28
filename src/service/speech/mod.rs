//! Dictation for the trade journal: the system's own speech recognition, on Windows only.
//!
//! The service is a narrow boundary: [`start`] begins one dictation and returns a [`Session`] the
//! frame loop polls for the transcript. Nothing here records audio to disk; the transcript is the
//! only result. On other platforms dictation is unavailable and the UI says so.

use crate::i18n::tr;
use crate::service::notify::Notify;
use crate::service::work_queue::Pending;
use std::sync::Arc;

/// The longest transcript the description field takes, in characters: the field's own limit.
const MAX_CHARS: usize = crate::model::paper::trade_journal::MAX_DESCRIPTION_BYTES / 4;

/// Why a dictation ended without a transcript.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeechError {
    /// The microphone is off for this app in the system's privacy settings.
    PermissionDenied,
    /// No speech recognizer is installed or the language is not supported.
    Unavailable,
    /// The recognizer heard nothing.
    NoSpeech,
    /// The recognizer failed (audio quality, network, unknown).
    RecognitionFailed,
    /// The user stopped the dictation.
    Cancelled,
}

impl SpeechError {
    /// The sentence shown under the description field. Empty for a cancellation, which is not an
    /// error the user needs to read.
    pub fn message(self) -> &'static str {
        match self {
            Self::PermissionDenied => {
                tr!("Microphone access is off. Turn it on in Windows Settings.")
            }
            Self::Unavailable => tr!("Dictation is not available on this computer."),
            Self::NoSpeech => tr!("No speech was heard. Try again."),
            Self::RecognitionFailed => tr!("Could not transcribe the recording. Try again."),
            Self::Cancelled => "",
        }
    }
}

/// One dictation under way: the transcript arrives through [`Session::poll`], and
/// [`Session::stop`] ends the listening early.
pub struct Session {
    pending: Pending<Result<String, SpeechError>>,
    stop: Arc<dyn Fn() + Send + Sync>,
}

impl Session {
    /// The transcript, once, when the dictation ends. `None` while it is still listening.
    pub fn poll(&mut self) -> Option<Result<String, SpeechError>> {
        self.pending.poll_or(|| Err(SpeechError::Unavailable))
    }

    /// Stops listening. The session still answers, with [`SpeechError::Cancelled`] or whatever was
    /// heard before the stop.
    pub fn stop(&self) {
        (self.stop)();
    }

    #[cfg(test)]
    pub(crate) fn from_parts(
        pending: Pending<Result<String, SpeechError>>,
        stop: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self { pending, stop }
    }
}

/// Whether this build can dictate at all.
pub const fn supported() -> bool {
    cfg!(windows)
}

/// Whether the microphone is allowed for this app right now. Only Windows has a permission to
/// check; elsewhere dictation is unavailable anyway.
pub fn microphone_allowed() -> bool {
    #[cfg(windows)]
    {
        platform_windows::microphone_allowed()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Starts one dictation. The user chose Speak, so this is where the system may ask for the
/// microphone.
pub fn start(notify: Option<Notify>) -> Session {
    #[cfg(windows)]
    {
        platform_windows::start(notify)
    }
    #[cfg(not(windows))]
    {
        let _ = notify;
        Session {
            pending: crate::service::work_queue::SPEECH
                .start(None, || Err(SpeechError::Unavailable)),
            stop: Arc::new(|| {}),
        }
    }
}

/// Adds a transcript to the description, with a space between it and what was already typed, and
/// never past the field's limit.
pub fn append_transcript(text: &mut String, transcript: &str) {
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return;
    }
    let separator = usize::from(!text.is_empty() && !text.ends_with(char::is_whitespace));
    let room = MAX_CHARS.saturating_sub(text.chars().count() + separator);
    if room == 0 {
        return;
    }
    if separator == 1 {
        text.push(' ');
    }
    text.extend(transcript.chars().take(room));
}

#[cfg(windows)]
mod platform_windows {
    use super::{Session, SpeechError};
    use crate::service::notify::Notify;
    use crate::service::work_queue;
    use std::sync::{Arc, Mutex};
    use windows::Media::SpeechRecognition::{
        ISpeechRecognitionConstraint, SpeechRecognitionCompilationResult, SpeechRecognitionResult,
        SpeechRecognitionResultStatus, SpeechRecognitionScenario, SpeechRecognitionTopicConstraint,
        SpeechRecognizer,
    };
    use windows::Security::Authorization::AppCapabilityAccess::{
        AppCapability, AppCapabilityAccessStatus,
    };
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    use windows::core::HSTRING;
    use windows_collections::IVector;
    use windows_future::IAsyncOperation;

    /// The thread's Windows Runtime apartment, initialized once and kept for the thread's life.
    /// A desktop windowing library may already have initialized this thread as STA, which is fine:
    /// the recognizer works in either. Uninitializing between calls invalidates the runtime's
    /// cached factories, so the apartment is never torn down.
    fn ensure_apartment() -> bool {
        thread_local! {
            static INITIALIZED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        }
        INITIALIZED.with(|initialized| {
            if let Some(ok) = initialized.get() {
                return ok;
            }
            let ok = match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                Ok(()) => true,
                Err(error) if error.code().0 == 0x80010106u32 as i32 => true,
                Err(_) => false,
            };
            initialized.set(Some(ok));
            ok
        })
    }

    pub(super) fn microphone_allowed() -> bool {
        if !ensure_apartment() {
            return false;
        }
        let Ok(capability) = AppCapability::Create(&HSTRING::from("microphone")) else {
            return false;
        };
        capability
            .CheckAccess()
            .is_ok_and(|status| status == AppCapabilityAccessStatus::Allowed)
    }

    pub(super) fn start(notify: Option<Notify>) -> Session {
        let shared: Arc<Mutex<Option<SpeechRecognizer>>> = Arc::new(Mutex::new(None));
        let stop = {
            let shared = Arc::clone(&shared);
            Arc::new(move || {
                let recognizer = shared.lock().ok().and_then(|slot| slot.clone());
                if let Some(recognizer) = recognizer {
                    let _ = recognizer.StopRecognitionAsync();
                }
            }) as Arc<dyn Fn() + Send + Sync>
        };
        let pending = work_queue::SPEECH.start(notify, move || recognize(shared));
        Session { pending, stop }
    }

    fn recognize(shared: Arc<Mutex<Option<SpeechRecognizer>>>) -> Result<String, SpeechError> {
        if !ensure_apartment() {
            return Err(SpeechError::Unavailable);
        }
        if !microphone_allowed() {
            return Err(SpeechError::PermissionDenied);
        }
        let language =
            SpeechRecognizer::SystemSpeechLanguage().map_err(|_| SpeechError::Unavailable)?;
        let recognizer =
            SpeechRecognizer::Create(&language).map_err(|_| SpeechError::Unavailable)?;
        let constraint = SpeechRecognitionTopicConstraint::Create(
            SpeechRecognitionScenario::Dictation,
            &HSTRING::from("dictation"),
        )
        .map_err(|_| SpeechError::Unavailable)?;
        let constraints: IVector<ISpeechRecognitionConstraint> = recognizer
            .Constraints()
            .map_err(|_| SpeechError::Unavailable)?;
        constraints
            .Append(&constraint)
            .map_err(|_| SpeechError::Unavailable)?;
        let compile: IAsyncOperation<SpeechRecognitionCompilationResult> = recognizer
            .CompileConstraintsAsync()
            .map_err(|_| SpeechError::Unavailable)?;
        let compiled = compile.join().map_err(|_| SpeechError::Unavailable)?;
        let status = compiled.Status().map_err(|_| SpeechError::Unavailable)?;
        if status != SpeechRecognitionResultStatus::Success {
            let _ = recognizer.Close();
            return Err(compile_error(status));
        }
        if let Ok(mut slot) = shared.lock() {
            *slot = Some(recognizer.clone());
        }
        let outcome = listen(&recognizer);
        if let Ok(mut slot) = shared.lock() {
            slot.take();
        }
        let _ = recognizer.Close();
        outcome
    }

    fn listen(recognizer: &SpeechRecognizer) -> Result<String, SpeechError> {
        let operation: IAsyncOperation<SpeechRecognitionResult> = recognizer
            .RecognizeAsync()
            .map_err(|_| SpeechError::RecognitionFailed)?;
        let result = operation
            .join()
            .map_err(|_| SpeechError::RecognitionFailed)?;
        let status = result
            .Status()
            .map_err(|_| SpeechError::RecognitionFailed)?;
        if status == SpeechRecognitionResultStatus::Success {
            let text = result
                .Text()
                .map_err(|_| SpeechError::RecognitionFailed)?
                .to_string_lossy();
            return if text.trim().is_empty() {
                Err(SpeechError::NoSpeech)
            } else {
                Ok(text)
            };
        }
        Err(result_error(status))
    }

    fn compile_error(status: SpeechRecognitionResultStatus) -> SpeechError {
        if status == SpeechRecognitionResultStatus::UserCanceled {
            SpeechError::Cancelled
        } else {
            SpeechError::Unavailable
        }
    }

    fn result_error(status: SpeechRecognitionResultStatus) -> SpeechError {
        if status == SpeechRecognitionResultStatus::UserCanceled {
            SpeechError::Cancelled
        } else if status == SpeechRecognitionResultStatus::TimeoutExceeded
            || status == SpeechRecognitionResultStatus::PauseLimitExceeded
        {
            SpeechError::NoSpeech
        } else if status == SpeechRecognitionResultStatus::MicrophoneUnavailable {
            SpeechError::PermissionDenied
        } else if status == SpeechRecognitionResultStatus::TopicLanguageNotSupported
            || status == SpeechRecognitionResultStatus::GrammarLanguageMismatch
            || status == SpeechRecognitionResultStatus::GrammarCompilationFailure
        {
            SpeechError::Unavailable
        } else {
            SpeechError::RecognitionFailed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transcript_joins_what_was_typed_with_one_space() {
        let mut text = String::new();
        append_transcript(&mut text, "  waited for the breakout  ");
        assert_eq!(text, "waited for the breakout");
        append_transcript(&mut text, "planned the exit");
        assert_eq!(text, "waited for the breakout planned the exit");
        let mut spaced = "note ".to_owned();
        append_transcript(&mut spaced, "more");
        assert_eq!(spaced, "note more");
        let mut blank = "note".to_owned();
        append_transcript(&mut blank, "   ");
        assert_eq!(blank, "note");
    }

    #[test]
    fn a_transcript_never_grows_past_the_field_limit() {
        let mut text = "x".repeat(MAX_CHARS - 2);
        append_transcript(&mut text, "abcdef");
        assert_eq!(text.chars().count(), MAX_CHARS);
        assert!(text.ends_with(" a"), "the space and one letter fit");
        let mut full = "x".repeat(MAX_CHARS);
        append_transcript(&mut full, "abcdef");
        assert_eq!(full.chars().count(), MAX_CHARS);
        assert!(full.ends_with('x'));
    }

    #[test]
    fn a_session_answers_once_and_stops_through_its_closure() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (sender, receiver) = std::sync::mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stopped);
        let mut session = Session::from_parts(
            Pending::from_receiver(receiver),
            Arc::new(move || flag.store(true, Ordering::SeqCst)),
        );
        assert_eq!(session.poll(), None);
        session.stop();
        assert!(stopped.load(Ordering::SeqCst));
        sender.send(Ok("hello".to_owned())).unwrap();
        assert_eq!(session.poll(), Some(Ok("hello".to_owned())));
        assert_eq!(session.poll(), None);
    }

    #[test]
    fn a_lost_job_reports_unavailable() {
        let (sender, receiver) = std::sync::mpsc::channel::<Result<String, SpeechError>>();
        drop(sender);
        let mut session = Session::from_parts(Pending::from_receiver(receiver), Arc::new(|| {}));
        assert_eq!(session.poll(), Some(Err(SpeechError::Unavailable)));
    }

    #[test]
    fn a_cancellation_has_no_message() {
        assert_eq!(SpeechError::Cancelled.message(), "");
        assert!(!SpeechError::PermissionDenied.message().is_empty());
        assert!(!SpeechError::Unavailable.message().is_empty());
        assert!(!SpeechError::NoSpeech.message().is_empty());
        assert!(!SpeechError::RecognitionFailed.message().is_empty());
    }
}
