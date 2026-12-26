pub use passgo_runtime::config::{ClientResources, ServerResources};
impl passgo_runtime::config::DeviceIdentity for super::Device {
    fn device_id(&self) -> &str {
        &self.id
    }
}
