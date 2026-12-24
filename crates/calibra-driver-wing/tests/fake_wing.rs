//! A stand-in for the console, speaking the part of the native protocol we use.
use calibra_device::{DelayUnit, DspDevice, OutputDelay};
use calibra_driver_wing::{WingDevice, ids::OUTPUTS};
use calibra_solver::Band;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Int(i32),
    Float(f32),
    Text(String),
}

#[derive(Default)]
struct Desk {
    values: HashMap<i32, Value>,
    ignore_writes: bool,
    log: Vec<(i32, Value)>,
}

/// libwing always connects to port 2222, so the tests take turns.
static PORT: Mutex<()> = Mutex::new(());

fn escaped(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .flat_map(|&b| if b == 0xdf { vec![0xdf, 0xde] } else { vec![b] })
        .collect()
}

fn serve() -> (Arc<Mutex<Desk>>, MutexGuard<'static, ()>) {
    let guard = PORT.lock().unwrap_or_else(|p| p.into_inner());
    let listener = TcpListener::bind("127.0.0.1:2222").expect("port 2222 is free");
    let desk = Arc::new(Mutex::new(Desk::default()));
    {
        let mut d = desk.lock().unwrap();
        for o in &OUTPUTS {
            d.values.insert(o.name, Value::Text(String::new()));
            d.values.insert(o.on, Value::Int(1));
            d.values.insert(o.model, Value::Text("STD".into()));
            d.values.insert(o.mix, Value::Float(100.0));
            let [on, unit, value] = o.delay;
            d.values.insert(on, Value::Int(0));
            d.values.insert(unit, Value::Text("M".into()));
            d.values.insert(value, Value::Float(0.1));
            d.values.insert(o.mute, Value::Int(0));
            d.values.insert(o.invert, Value::Int(0));
            for [g, f, q] in o.bands {
                d.values.insert(g, Value::Float(0.0));
                d.values.insert(f, Value::Float(1000.0));
                d.values.insert(q, Value::Float(2.0));
            }
        }
        d.values
            .insert(OUTPUTS[0].name, Value::Text("FACADE".into()));
    }
    let shared = desk.clone();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        drop(listener); // free the port for the next test as soon as possible
        let mut input = std::io::BufReader::new(stream.try_clone().unwrap())
            .bytes()
            .map_while(Result::ok);
        // Reads one byte of a payload, undoing the 0xdf 0xde escape.
        let take = |input: &mut dyn Iterator<Item = u8>| -> Option<u8> {
            let b = input.next()?;
            if b == 0xdf {
                input.next()?;
            }
            Some(b)
        };
        let word = |input: &mut dyn Iterator<Item = u8>| -> Option<[u8; 4]> {
            Some([take(input)?, take(input)?, take(input)?, take(input)?])
        };
        let mut id = 0;
        while let Some(cmd) = input.next() {
            let value = match cmd {
                0xdf => {
                    input.next(); // channel selection
                    continue;
                }
                0xd7 => {
                    let Some(w) = word(&mut input) else { break };
                    id = i32::from_be_bytes(w);
                    continue;
                }
                0xdc => {
                    let d = shared.lock().unwrap();
                    let mut reply = vec![0xd7];
                    reply.extend(escaped(&id.to_be_bytes()));
                    match d.values.get(&id) {
                        Some(Value::Int(v)) if (0..=0x3f).contains(v) => reply.push(*v as u8),
                        Some(Value::Int(v)) => {
                            reply.push(0xd4);
                            reply.extend(escaped(&v.to_be_bytes()));
                        }
                        Some(Value::Float(v)) => {
                            reply.push(0xd5);
                            reply.extend(escaped(&v.to_be_bytes()));
                        }
                        Some(Value::Text(t)) if t.is_empty() => reply.push(0xd0),
                        Some(Value::Text(t)) => {
                            reply.push(0x7f + t.len() as u8);
                            reply.extend(t.bytes());
                        }
                        None => {}
                    }
                    reply.push(0xde);
                    if stream.write_all(&reply).is_err() {
                        break;
                    }
                    continue;
                }
                0xd5 => match word(&mut input) {
                    Some(w) => Value::Float(f32::from_be_bytes(w)),
                    None => break,
                },
                0..=0x3f => Value::Int(cmd as i32),
                // short strings carry their length in the command byte
                0x80..=0xbf => {
                    let text: Option<Vec<u8>> = (0..cmd - 0x7f).map(|_| take(&mut input)).collect();
                    let Some(text) = text else { break };
                    Value::Text(String::from_utf8_lossy(&text).into_owned())
                }
                _ => continue,
            };
            let mut d = shared.lock().unwrap();
            d.log.push((id, value.clone()));
            if !d.ignore_writes {
                d.values.insert(id, value);
            }
        }
    });
    (desk, guard)
}

fn band(freq: f32, gain_db: f32, q: f32) -> Band {
    Band { freq, gain_db, q }
}

#[test]
fn lists_outputs_with_their_console_names() {
    let (_desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    let outputs = wing.outputs().unwrap();
    assert_eq!(outputs.len(), 12);
    assert_eq!(outputs[0].key, "main1");
    assert!(outputs[0].label.contains("FACADE"), "{}", outputs[0].label);
    assert!(
        outputs[4].label.starts_with("Matrice 1"),
        "{}",
        outputs[4].label
    );
}

#[test]
fn writes_six_bands_flattens_the_rest_and_reads_them_back() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    desk.lock()
        .unwrap()
        .values
        .insert(OUTPUTS[0].bands[5][0], Value::Float(6.0));
    wing.write_bands("main1", &[band(80.0, -5.04, 4.0), band(3000.0, -2.0, 1.2)])
        .unwrap();
    let eq = wing.read_eq("main1").unwrap();
    assert_eq!(eq.blocker, None);
    assert_eq!(eq.bands.len(), 6);
    assert!((eq.bands[0].freq - 80.0).abs() < 0.01 && (eq.bands[0].gain_db + 5.04).abs() < 0.01);
    assert!((eq.bands[1].q - 1.2).abs() < 0.01);
    assert!(eq.bands[2..].iter().all(|b| b.gain_db == 0.0));
}

#[test]
fn refuses_to_write_an_equalizer_that_is_off_or_another_model() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    for (id, value, word) in [
        (OUTPUTS[0].on, Value::Int(0), "désactivé"),
        (OUTPUTS[0].model, Value::Text("SOUL".into()), "SOUL"),
        (OUTPUTS[0].mix, Value::Float(50.0), "mix"),
    ] {
        let before = desk.lock().unwrap().values.insert(id, value).unwrap();
        assert!(
            wing.read_eq("main1")
                .unwrap()
                .blocker
                .unwrap()
                .contains(word)
        );
        assert!(wing.write_bands("main1", &[band(80.0, -5.0, 4.0)]).is_err());
        desk.lock().unwrap().values.insert(id, before);
    }
    assert_eq!(
        desk.lock().unwrap().values[&OUTPUTS[0].bands[0][0]],
        Value::Float(0.0)
    );
}

#[test]
fn reports_a_write_the_console_did_not_take() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    desk.lock().unwrap().ignore_writes = true;
    let error = wing
        .write_bands("main1", &[band(80.0, -5.0, 4.0)])
        .unwrap_err();
    assert!(error.to_string().contains("relecture"), "{error}");
}

#[test]
fn gives_up_when_the_console_does_not_answer() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    desk.lock().unwrap().values.clear();
    assert!(wing.read_eq("main1").is_err());
}

#[test]
fn rejects_an_unknown_output_and_keeps_values_within_the_console_range() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    assert!(wing.read_eq("main9").is_err());
    wing.write_bands("mtx8", &[band(5.0, 40.0, 100.0)]).unwrap();
    let d = desk.lock().unwrap();
    let [g, f, q] = OUTPUTS[11].bands[0];
    assert_eq!(
        (&d.values[&g], &d.values[&f], &d.values[&q]),
        (
            &Value::Float(15.0),
            &Value::Float(20.0),
            &Value::Float(10.0)
        )
    );
}

#[test]
fn reads_writes_and_puts_back_an_output_delay() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    let before = wing.read_delay("mtx1").unwrap().unwrap();
    assert!((before.ms() - 0.0).abs() < 1e-6, "switched off");
    let wanted = OutputDelay {
        on: true,
        unit: DelayUnit::Milliseconds,
        value: 12.3,
    };
    wing.write_delay("mtx1", &wanted).unwrap();
    assert_eq!(wing.read_delay("mtx1").unwrap().unwrap(), wanted);
    wing.write_delay("mtx1", &before).unwrap();
    assert_eq!(wing.read_delay("mtx1").unwrap().unwrap(), before);
    desk.lock().unwrap().ignore_writes = true;
    let error = wing.write_delay("mtx1", &wanted).unwrap_err();
    assert!(error.to_string().contains("relecture"), "{error}");
}

/// Changing the unit of a delay that is running would play a wrong time: on
/// the real console the number keeps its place on the scale, not its duration.
#[test]
fn switches_a_running_delay_off_before_changing_its_unit() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    let [on, unit, _] = OUTPUTS[0].delay;
    desk.lock().unwrap().values.insert(on, Value::Int(1));
    let wanted = OutputDelay {
        on: true,
        unit: DelayUnit::Milliseconds,
        value: 24.0,
    };
    wing.write_delay("main1", &wanted).unwrap();
    let log = desk.lock().unwrap().log.clone();
    let off = log.iter().position(|w| *w == (on, Value::Int(0)));
    let changed = log.iter().position(|w| w.0 == unit);
    assert!(off.is_some() && off < changed, "{log:?}");
}

#[test]
fn mutes_and_inverts_an_output_and_checks_the_console_took_it() {
    let (desk, _guard) = serve();
    let mut wing = WingDevice::connect("127.0.0.1").unwrap();
    assert_eq!(wing.read_mute("mtx2").unwrap(), Some(false));
    wing.write_mute("mtx2", true).unwrap();
    wing.write_polarity("mtx2", true).unwrap();
    assert_eq!(wing.read_mute("mtx2").unwrap(), Some(true));
    assert_eq!(wing.read_polarity("mtx2").unwrap(), Some(true));
    assert_eq!(wing.read_mute("mtx1").unwrap(), Some(false));
    desk.lock().unwrap().ignore_writes = true;
    assert!(wing.write_mute("mtx2", false).is_err());
}
