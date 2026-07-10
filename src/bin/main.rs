//! Application orchestration entry point for the ESP32-S3-BOX demo.

#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]

use core::net::SocketAddr;
use core::ptr::addr_of_mut;

use cutebot::app::{Mode, State, EMOTION_CHANNEL, PROCESSING, RECORDED_DATA, SOUND_FX_CHANNEL};
use cutebot::audio;
use cutebot::gemini;
use cutebot::net;
use cutebot::println;
use embassy_executor::Spawner;
use embassy_net::StackResources;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::ram;
use esp_hal::system::{CpuControl, Stack};
use esp_hal::timer::systimer::SystemTimer;

extern crate alloc;

esp_bootloader_esp_idf::esp_app_desc!();

const SSID: &str = env!("SSID");
const PASSWORD: &str = env!("PASSWORD");
const GEMINI_HOST: &str = "generativelanguage.googleapis.com";

static mut APP_CORE_STACK: Stack<8192> = Stack::new();

macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::psram_allocator!(peripherals.PSRAM, esp_hal::psram);
    esp_alloc::heap_allocator!(size: 32 * 1024);
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);

    let timer0 = SystemTimer::new(peripherals.SYSTIMER);
    let sw_int =
        esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timer0.alarm0, sw_int.software_interrupt0);

    println!("Embassy initialized");

    let rng = esp_hal::rng::Rng::new();

    let station_config = esp_radio::wifi::Config::Station(
        esp_radio::wifi::sta::StationConfig::default()
            .with_ssid(SSID)
            .with_password(PASSWORD.into()),
    );

    let (wifi_controller, interfaces) = esp_radio::wifi::new(
        peripherals.WIFI,
        esp_radio::wifi::ControllerConfig::default().with_initial_config(station_config),
    )
    .unwrap();

    let mut cpu_control = CpuControl::new(peripherals.CPU_CTRL);
    let _ui_core = cpu_control
        .start_app_core(unsafe { &mut *addr_of_mut!(APP_CORE_STACK) }, move || {
            cutebot::ui::run_ui();
        })
        .unwrap();

    let config = embassy_net::Config::dhcpv4(Default::default());
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;

    let (stack, runner) = embassy_net::new(
        interfaces.station,
        config,
        mk_static!(StackResources<3>, StackResources::<3>::new()),
        seed,
    );

    net::spawn(&spawner, wifi_controller, runner);

    println!("Waiting for network...");
    stack.wait_link_up().await;
    stack.wait_config_up().await;
    if let Some(config) = stack.config_v4() {
        println!("Got IP: {}", config.address);
    }

    audio::spawn(&spawner);

    let gemini_addr = resolve_gemini_addr(&stack).await;

    let state = embassy_net::tcp::client::TcpClientState::<2, 4096, 4096>::new();
    let tcp = embassy_net::tcp::client::TcpClient::new(stack, &state);

    Timer::after(Duration::from_millis(1500)).await;
    cutebot::app::MODE.store(Mode::Visuals as u32, core::sync::atomic::Ordering::SeqCst);

    loop {
        let data = RECORDED_DATA.wait().await;

        cutebot::app::STATE.store(
            State::WaitingForAnswer as u32,
            core::sync::atomic::Ordering::SeqCst,
        );

        let mut response_buf = [0u8; 4096];
        match gemini::generate_content(&tcp, gemini_addr, data, &mut response_buf).await {
            Ok(len) => {
                let response = core::str::from_utf8(&response_buf[..len]).unwrap_or_default();
                if let Some(emotion) = gemini::parse_emotion(response) {
                    println!("emotion: {:?}", emotion);
                    cutebot::app::STATE
                        .store(State::Normal as u32, core::sync::atomic::Ordering::SeqCst);
                    EMOTION_CHANNEL.signal(emotion);
                    SOUND_FX_CHANNEL.signal(emotion.into());
                } else {
                    println!("Gemini request failed or returned unexpected response");
                    cutebot::app::STATE
                        .store(State::Error as u32, core::sync::atomic::Ordering::SeqCst);
                }
            }
            Err(_) => {
                println!("Gemini request failed");
                cutebot::app::STATE
                    .store(State::Error as u32, core::sync::atomic::Ordering::SeqCst);
            }
        }

        PROCESSING.store(false, core::sync::atomic::Ordering::SeqCst);
    }
}

async fn resolve_gemini_addr(stack: &embassy_net::Stack<'static>) -> SocketAddr {
    let addresses = stack
        .dns_query(GEMINI_HOST, smoltcp::wire::DnsQueryType::A)
        .await
        .expect("DNS lookup for Gemini API failed");

    let address = addresses
        .first()
        .expect("DNS query returned no addresses for Gemini API");

    println!("Resolved {GEMINI_HOST} to {address}");

    match address {
        embassy_net::IpAddress::Ipv4(ipv4_addr) => {
            let octs = ipv4_addr.octets();
            SocketAddr::V4(core::net::SocketAddrV4::new(
                core::net::Ipv4Addr::new(octs[0], octs[1], octs[2], octs[3]),
                443,
            ))
        }
    }
}

#[no_mangle]
fn custom_halt() {
    loop {}
}
