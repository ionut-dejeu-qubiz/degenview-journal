use crate::host::pine::scanner::ScannerHost;
use crate::model::pine::scanner::ScannerConfig;
use crate::store::SharedStore;
use crate::ui::chart::symbol_picker::SymbolPicker;

pub(super) struct ScannerTab {
    pub(super) host: ScannerHost,
    pub(super) picker: SymbolPicker,
    pub(super) notice: Option<String>,
}

impl ScannerTab {
    pub(super) fn new(id: u64, config: ScannerConfig, store: SharedStore) -> Self {
        Self {
            host: ScannerHost::new(id, config),
            picker: SymbolPicker::new(store),
            notice: None,
        }
    }

    pub(super) fn id(&self) -> u64 {
        self.host.id()
    }
}
