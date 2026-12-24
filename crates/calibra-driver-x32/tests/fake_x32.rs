//! A stand-in for the console: OSC over UDP, as described in P.-G. Maillot's document.
use calibra_device::DspDevice;
use calibra_driver_x32::X32Device;
use calibra_solver::Band;
use rosc::{OscMessage, OscPacket, OscType};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Desk {
    values: HashMap<String, OscType>,
    ignore_writes: bool,
    /// Number of incoming datagrams to lose, as a busy Wi-Fi would.
    drop: usize,
}

const LCUT: i32 = 0;
const PEQ: i32 = 2;

fn serve() -> (Arc<Mutex<Desk>>, String) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let desk = Arc::new(Mutex::new(Desk::default()));
    {
        let mut d = desk.lock().unwrap();
        for base in [
            "/main/st", "/main/m", "/mtx/01", "/mtx/02", "/mtx/03", "/mtx/04", "/mtx/05", "/mtx/06",
        ] {
            d.values.insert(
                format!("{base}/config/name"),
                OscType::String(String::new()),
            );
            d.values.insert(format!("{base}/eq/on"), OscType::Int(1));
            for band in 1..=6 {
                d.values
                    .insert(format!("{base}/eq/{band}/type"), OscType::Int(PEQ));
                for p in ["f", "g", "q"] {
                    d.values
                        .insert(format!("{base}/eq/{band}/{p}"), OscType::Float(0.5));
                }
            }
        }
        d.values.insert(
            "/main/st/config/name".into(),
            OscType::String("FACADE".into()),
        );
    }
    let shared = desk.clone();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 1024];
        while let Ok((n, from)) = socket.recv_from(&mut buffer) {
            let Ok((_, OscPacket::Message(m))) = rosc::decoder::decode_udp(&buffer[..n]) else {
                continue;
            };
            let mut d = shared.lock().unwrap();
            if d.drop > 0 {
                d.drop -= 1;
                continue;
            }
            let reply = if m.addr == "/xinfo" {
                Some(
                    ["192.168.1.62", "X32-02-4A-53", "X32", "3.04"]
                        .map(|s| OscType::String(s.into()))
                        .to_vec(),
                )
            } else if let Some(value) = m.args.first() {
                if !d.ignore_writes {
                    d.values.insert(m.addr.clone(), value.clone());
                }
                None
            } else {
                d.values.get(&m.addr).map(|v| vec![v.clone()])
            };
            if let Some(args) = reply {
                let packet = OscPacket::Message(OscMessage { addr: m.addr, args });
                socket
                    .send_to(&rosc::encoder::encode(&packet).unwrap(), from)
                    .unwrap();
            }
        }
    });
    (desk, address)
}

fn band(freq: f32, gain_db: f32, q: f32) -> Band {
    Band { freq, gain_db, q }
}

fn float(desk: &Mutex<Desk>, address: &str) -> f32 {
    match desk.lock().unwrap().values[address] {
        OscType::Float(v) => v,
        ref other => panic!("{address}: {other:?}"),
    }
}

#[test]
fn lists_the_outputs_with_their_console_names() {
    let (_desk, address) = serve();
    let outputs = X32Device::connect(&address).unwrap().outputs().unwrap();
    assert_eq!(outputs.len(), 8);
    assert!(outputs[0].label.contains("FACADE"), "{}", outputs[0].label);
    assert_eq!(outputs[2].key, "mtx1");
}

#[test]
fn encodes_values_the_way_the_console_expects() {
    let (desk, address) = serve();
    let mut x32 = X32Device::connect(&address).unwrap();
    // the ends of each scale; Q is inverted: 0.0 is 10, 1.0 is 0.3
    x32.write_bands(
        "st",
        &[
            band(20.0, -15.0, 10.0),
            band(20_000.0, 15.0, 0.3),
            band(632.456, 0.0, 1.732),
        ],
    )
    .unwrap();
    let read = |p: &str| float(&desk, &format!("/main/st/eq/{p}"));
    assert_eq!((read("1/f"), read("1/g"), read("1/q")), (0.0, 0.0, 0.0));
    assert_eq!((read("2/f"), read("2/g"), read("2/q")), (1.0, 1.0, 1.0));
    assert!((read("3/f") - 0.5).abs() < 0.003 && (read("3/q") - 0.5).abs() < 0.01);
    let eq = x32.read_eq("st").unwrap();
    assert_eq!(eq.slots, 6);
    assert!((eq.bands[1].gain_db - 15.0).abs() < 0.01 && (eq.bands[1].q - 0.3).abs() < 0.01);
    // flattened bands
    assert!((read("4/g") - 0.5).abs() < 0.001);
}

#[test]
fn never_touches_a_low_cut_or_a_shelf() {
    let (desk, address) = serve();
    desk.lock()
        .unwrap()
        .values
        .insert("/main/st/eq/1/type".into(), OscType::Int(LCUT));
    let mut x32 = X32Device::connect(&address).unwrap();
    assert_eq!(x32.read_eq("st").unwrap().slots, 5);
    x32.write_bands("st", &[band(80.0, -5.0, 4.0)]).unwrap();
    assert_eq!(float(&desk, "/main/st/eq/1/f"), 0.5);
    assert_eq!(float(&desk, "/main/st/eq/1/g"), 0.5);
    assert!(
        float(&desk, "/main/st/eq/2/f") < 0.25,
        "the correction goes to the next bell"
    );
    assert!(x32.write_bands("st", &[band(80.0, -1.0, 1.0); 6]).is_err());
}

#[test]
fn refuses_an_equalizer_that_is_off_or_has_no_bell() {
    let (desk, address) = serve();
    let mut x32 = X32Device::connect(&address).unwrap();
    desk.lock()
        .unwrap()
        .values
        .insert("/main/st/eq/on".into(), OscType::Int(0));
    assert!(
        x32.read_eq("st")
            .unwrap()
            .blocker
            .unwrap()
            .contains("désactivé")
    );
    assert!(x32.write_bands("st", &[band(80.0, -5.0, 4.0)]).is_err());
    for b in 1..=6 {
        desk.lock()
            .unwrap()
            .values
            .insert(format!("/mtx/01/eq/{b}/type"), OscType::Int(LCUT));
    }
    assert!(
        x32.read_eq("mtx1")
            .unwrap()
            .blocker
            .unwrap()
            .contains("PEQ")
    );
}

#[test]
fn survives_lost_datagrams() {
    let (desk, address) = serve();
    let mut x32 = X32Device::connect(&address).unwrap();
    desk.lock().unwrap().drop = 2;
    x32.write_bands("st", &[band(80.0, -5.0, 4.0)]).unwrap();
}

#[test]
fn reports_a_write_the_console_did_not_take() {
    let (desk, address) = serve();
    let mut x32 = X32Device::connect(&address).unwrap();
    desk.lock().unwrap().ignore_writes = true;
    let error = x32.write_bands("st", &[band(80.0, -5.0, 4.0)]).unwrap_err();
    assert!(error.to_string().contains("relecture"), "{error}");
}

#[test]
fn says_so_when_nobody_answers() {
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let error = X32Device::connect(&silent.local_addr().unwrap().to_string())
        .err()
        .unwrap();
    assert!(error.to_string().contains("ne répond pas"), "{error}");
}

#[test]
fn discovers_a_console_that_answers() {
    let (_desk, address) = serve();
    let found = calibra_driver_x32::discover_at(address.parse().unwrap()).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].1.contains("X32-02-4A-53"), "{}", found[0].1);
}
