use anyhow::{anyhow, Result};
use midir::{Ignore, MidiInput, MidiInputConnection};
use rig_core::MidiTrigger;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MidiPortInfo {
    pub index: usize,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MidiEventMsg {
    pub trigger: MidiTrigger,
    /// Normalized 0.0..=1.0 value (CC/Note velocity, or 1.0 for Program Change).
    pub value: f32,
    pub raw_value: u8,
    pub description: String,
}

pub struct MidiManager {
    _conn: Option<MidiInputConnection<()>>,
    pub connected_port: Option<String>,
}

impl Default for MidiManager {
    fn default() -> Self {
        Self {
            _conn: None,
            connected_port: None,
        }
    }
}

impl MidiManager {
    pub fn list_ports() -> Vec<MidiPortInfo> {
        let Ok(midi_in) = MidiInput::new("RigFoundry-Scan") else {
            return Vec::new();
        };
        midi_in
            .ports()
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let name = midi_in.port_name(p).ok()?;
                Some(MidiPortInfo { index: i, name })
            })
            .collect()
    }

    pub fn connect<F>(&mut self, port_name: Option<&str>, mut on_event: F) -> Result<()>
    where
        F: FnMut(MidiEventMsg) + Send + 'static,
    {
        self._conn = None;
        self.connected_port = None;

        let mut midi_in = MidiInput::new("RigFoundry")?;
        midi_in.ignore(Ignore::Sysex | Ignore::Time | Ignore::ActiveSense);
        let ports = midi_in.ports();
        if ports.is_empty() {
            return Ok(());
        }

        let chosen = if let Some(target) = port_name {
            ports.iter().find(|p| midi_in.port_name(p).ok().as_deref() == Some(target))
        } else {
            ports.first()
        };

        let Some(port) = chosen else {
            warn!("Requested MIDI port {:?} not found", port_name);
            return Err(anyhow!("MIDI port not found"));
        };
        let resolved_name = midi_in.port_name(port).unwrap_or_else(|_| "MIDI In".into());

        let conn = midi_in
            .connect(
                port,
                "rigfoundry-in",
                move |_stamp, message, _| {
                    if let Some(ev) = parse_midi_message(message) {
                        on_event(ev);
                    }
                },
                (),
            )
            .map_err(|e| anyhow!("MIDI connect failed: {}", e))?;

        info!("Connected MIDI input: {}", resolved_name);
        self.connected_port = Some(resolved_name);
        self._conn = Some(conn);
        Ok(())
    }

    pub fn disconnect(&mut self) {
        self._conn = None;
        self.connected_port = None;
    }
}

pub fn parse_midi_message(msg: &[u8]) -> Option<MidiEventMsg> {
    if msg.is_empty() {
        return None;
    }
    let status = msg[0] & 0xF0;
    let channel = (msg[0] & 0x0F) + 1; // 1..=16 human-readable channel
    match status {
        0xB0 if msg.len() >= 3 => {
            let cc = msg[1];
            let val = msg[2];
            Some(MidiEventMsg {
                trigger: MidiTrigger::Cc { channel, controller: cc },
                value: (val as f32) / 127.0,
                raw_value: val,
                description: format!("Ch {} CC {} ({})", channel, cc, val),
            })
        }
        0x90 if msg.len() >= 3 && msg[2] > 0 => {
            let note = msg[1];
            let vel = msg[2];
            Some(MidiEventMsg {
                trigger: MidiTrigger::Note { channel, note },
                value: (vel as f32) / 127.0,
                raw_value: vel,
                description: format!("Ch {} Note {} ({})", channel, note, vel),
            })
        }
        0xC0 if msg.len() >= 2 => {
            let prog = msg[1];
            Some(MidiEventMsg {
                trigger: MidiTrigger::ProgramChange { channel, program: prog },
                value: 1.0,
                raw_value: prog,
                description: format!("Ch {} PC {}", channel, prog),
            })
        }
        _ => None,
    }
}
