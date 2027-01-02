use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::ops::Deref;
use datex_core::macros::Datex;
use datex_core::network::com_hub::errors::ComInterfaceCreateError;
use datex_core::network::com_hub::managers::com_interface_manager::ComInterfaceAsyncFactoryResult;
use datex_core::network::com_interfaces::com_interface::factory::{ComInterfaceAsyncFactory, ComInterfaceConfiguration, SendCallback, SendFailure, SendSuccess, SocketConfiguration, SocketProperties};
use datex_core::network::com_interfaces::com_interface::properties::{ComInterfaceProperties, InterfaceDirection, ReconnectionConfig};
use datex_core::network::com_interfaces::default_setup_data::serial::serial_device::SerialDeviceInterfaceSetupData;
use embassy_net::Stack;
use esp_hal::usb::usb_serial_jtag::{Config, UsbSerialJtag};
use crate::hal::rng::RngHal;
use esp_hal::peripherals::USB_DEVICE;
use core::cell::RefCell;
use embassy_sync::{blocking_mutex::raw::NoopRawMutex, mutex::Mutex};
use embassy_time::{with_timeout, Duration};

const SEND_TIMEOUT: Duration = Duration::from_secs(1);

static mut GLOBAL_STATE: Option<SerialDeviceInterfaceEmbeddedGlobalState> = None;

pub struct SerialDeviceInterfaceEmbeddedGlobalState {
    pub usb_device: USB_DEVICE<'static>,
}

impl SerialDeviceInterfaceEmbeddedGlobalState {
    pub fn set_global_state(
        global_state: SerialDeviceInterfaceEmbeddedGlobalState,
    ) {
        unsafe { GLOBAL_STATE = Some(global_state) }
    }
}

#[derive(Datex, Clone)]
#[datex(structural)]
pub struct SerialDeviceInterfaceSetupDataEmbedded(pub SerialDeviceInterfaceSetupData);
impl Deref for SerialDeviceInterfaceSetupDataEmbedded {
    type Target = SerialDeviceInterfaceSetupData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl SerialDeviceInterfaceSetupDataEmbedded {
     async fn create_interface(self) -> Result<ComInterfaceConfiguration, ComInterfaceCreateError> {
         let usb_device = unsafe { core::ptr::replace(&raw mut GLOBAL_STATE, None) }
             .ok_or_else(|| {
                 ComInterfaceCreateError::invalid_setup_data(
                     "serial-device: global state not set, or USB_DEVICE already in use",
                 )
             })?
             .usb_device;

         #[cfg(feature = "target_esp32s3")]
         let (dp, dm) = unsafe {
             (esp_hal::peripherals::GPIO20::steal(), esp_hal::peripherals::GPIO19::steal())
         };
         #[cfg(feature = "target_esp32c3")]
         let (dp, dm) = unsafe {
             (esp_hal::peripherals::GPIO19::steal(), esp_hal::peripherals::GPIO18::steal())
         };

         let (mut rx, tx) = UsbSerialJtag::new(usb_device, dp, dm, Config::default())
             .map_err(|_| {
                 ComInterfaceCreateError::invalid_setup_data(
                     "serial-device: could not initialize USB Serial/JTAG",
                 )
             })?
             .into_async()
             .split();

         let tx = Rc::new(Mutex::<NoopRawMutex, _>::new(tx));

         Ok(ComInterfaceConfiguration::new_multi_socket(
             Self::get_default_properties(),
             async gen move {
                 let mut buf = [0u8; 128];
                 let n = rx.read_async(&mut buf).await.unwrap();
                 let first = buf[..n].to_vec();

                 yield Ok(SocketConfiguration::new_in_out(
                     SocketProperties::new(InterfaceDirection::InOut, 1),
                     async gen move {
                         yield Ok(first);
                         loop {
                             let n = rx.read_async(&mut buf).await.unwrap();
                             if n == 0 { break; }
                             yield Ok(buf[..n].to_vec());
                         }
                     },
                     SendCallback::new_async(move |block: Vec<u8>| {
                         let tx = tx.clone();
                         async move {
                             let mut tx = tx.lock().await;
                             let mut sent = 0;
                             while sent < block.len() {
                                 match with_timeout(SEND_TIMEOUT, tx.write_async(&block[sent..])).await {
                                     Ok(Ok(n)) => sent += n,
                                     _ => return Err(SendFailure::new(block)),
                                 }
                             }
                             match with_timeout(SEND_TIMEOUT, tx.flush_async()).await {
                                 Ok(Ok(())) => Ok(SendSuccess::Sent),
                                 _ => Err(SendFailure::new(block)),
                             }
                         }
                     }),
                 ));
             },
         ))
    }
}

impl ComInterfaceAsyncFactory for SerialDeviceInterfaceSetupDataEmbedded {
    fn create_interface(self) -> ComInterfaceAsyncFactoryResult {
        Box::pin(self.create_interface())
    }

    fn get_default_properties() -> ComInterfaceProperties {
        SerialDeviceInterfaceSetupData::get_default_properties()
    }

    fn get_reconnection_config() -> ReconnectionConfig {
        SerialDeviceInterfaceSetupData::get_reconnection_config()
    }
}