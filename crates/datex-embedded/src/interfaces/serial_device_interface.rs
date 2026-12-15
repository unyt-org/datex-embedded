use alloc::vec::Vec;
use core::ops::Deref;
use datex_core::macros::Datex;
use datex_core::network::com_hub::errors::ComInterfaceCreateError;
use datex_core::network::com_interfaces::com_interface::factory::{ComInterfaceAsyncFactory, ComInterfaceConfiguration, SendCallback, SocketConfiguration, SocketProperties};
use datex_core::network::com_interfaces::com_interface::properties::{ComInterfaceProperties, InterfaceDirection, ReconnectionConfig};
use datex_core::network::com_interfaces::default_setup_data::serial::serial_device::SerialDeviceInterfaceSetupData;

#[derive(Datex, Clone)]
#[datex(structural)]
pub struct SerialDeviceInterfaceSetupDataEmbedded(pub SerialDeviceInterfaceSetupData);
impl Deref for SerialDeviceInterfaceSetupDataEmbedded {
    type Target = SerialDeviceInterfaceSetupData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl ComInterfaceAsyncFactory for SerialDeviceInterfaceSetupDataEmbedded {
    async fn create_interface(self) -> Result<ComInterfaceConfiguration, ComInterfaceCreateError> {
        Ok(ComInterfaceConfiguration::new_single_socket(
            ComInterfaceProperties {
                ..Self::get_default_properties()
            },
            SocketConfiguration::new_in_out(
                SocketProperties::new(InterfaceDirection::InOut, 1),
                async gen move {

                },
                SendCallback::new_sync(move |block: Vec<u8>| {
                  todo!()
                }),
            ),
        ))
    }

    fn get_default_properties() -> ComInterfaceProperties {
        SerialDeviceInterfaceSetupData::get_default_properties()
    }

    fn get_reconnection_config() -> ReconnectionConfig {
        SerialDeviceInterfaceSetupData::get_reconnection_config()
    }
}