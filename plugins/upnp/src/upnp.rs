//! The three services of a UPnP AV MediaRenderer: their descriptions and
//! actions.

use std::fmt::Write;
use std::sync::Arc;

use roxmltree::Document;

use crate::didl::{escape, format_time, parse_time};
use crate::engine::{Command, Failure, Remote};
use crate::state::{Media, Shared, State, Transport};

pub const DEVICE_TYPE: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    AvTransport,
    RenderingControl,
    ConnectionManager,
}

impl Service {
    pub const ALL: [Self; 3] = [Self::AvTransport, Self::RenderingControl, Self::ConnectionManager];

    pub const fn name(self) -> &'static str {
        match self {
            Self::AvTransport => "AVTransport",
            Self::RenderingControl => "RenderingControl",
            Self::ConnectionManager => "ConnectionManager",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }

    pub fn urn(self) -> String {
        format!("urn:schemas-upnp-org:service:{}:1", self.name())
    }
}

/// Formats the decoder plays.
const MIME_TYPES: &[&str] = &[
    "audio/flac",
    "audio/x-flac",
    "audio/mpeg",
    "audio/mp3",
    "audio/mp4",
    "audio/x-m4a",
    "audio/m4a",
    "audio/aac",
    "audio/x-aac",
    "audio/vnd.dlna.adts",
    "audio/wav",
    "audio/x-wav",
    "audio/wave",
    "audio/aiff",
    "audio/x-aiff",
    "audio/ogg",
    "application/ogg",
    "audio/L16;rate=44100;channels=2",
    "audio/L16;rate=48000;channels=2",
    "audio/L16",
];

pub fn sink_protocols() -> String {
    let all: Vec<String> = MIME_TYPES.iter().map(|m| format!("http-get:*:{m}:*")).collect();
    all.join(",")
}

pub fn description(name: &str, uuid: &str) -> String {
    let mut services = String::new();
    for s in Service::ALL {
        let (urn, name) = (s.urn(), s.name());
        let _ = write!(
            services,
            "<service><serviceType>{urn}</serviceType><serviceId>urn:upnp-org:serviceId:{name}</serviceId>\
             <SCPDURL>/scpd/{name}.xml</SCPDURL><controlURL>/control/{name}</controlURL>\
             <eventSubURL>/event/{name}</eventSubURL></service>"
        );
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <root xmlns=\"urn:schemas-upnp-org:device-1-0\"><specVersion><major>1</major><minor>0</minor></specVersion>\
         <device><deviceType>{DEVICE_TYPE}</deviceType><friendlyName>{}</friendlyName>\
         <manufacturer>RSPlayer</manufacturer><manufacturerURL>https://github.com/ljufa/rsplayer</manufacturerURL>\
         <modelDescription>RSPlayer UPnP/DLNA renderer</modelDescription><modelName>RSPlayer</modelName>\
         <modelNumber>{}</modelNumber><UDN>uuid:{uuid}</UDN>\
         <dlna:X_DLNADOC xmlns:dlna=\"urn:schemas-dlna-org:device-1-0\">DMR-1.50</dlna:X_DLNADOC>\
         <serviceList>{services}</serviceList></device></root>",
        escape(name),
        env!("CARGO_PKG_VERSION"),
    )
}

/// An action: its name, then `in` or `out` arguments with their state
/// variables.
type Action = (&'static str, &'static [(&'static str, bool, &'static str)]);
/// A state variable: name, type, evented, allowed values.
type Variable = (&'static str, &'static str, bool, &'static [&'static str]);

const IN: bool = true;
const OUT: bool = false;
const ID: (&str, bool, &str) = ("InstanceID", IN, "A_ARG_TYPE_InstanceID");
const CHANNEL: (&str, bool, &str) = ("Channel", IN, "A_ARG_TYPE_Channel");

const AV_ACTIONS: &[Action] = &[
    (
        "SetAVTransportURI",
        &[
            ID,
            ("CurrentURI", IN, "AVTransportURI"),
            ("CurrentURIMetaData", IN, "AVTransportURIMetaData"),
        ],
    ),
    (
        "SetNextAVTransportURI",
        &[
            ID,
            ("NextURI", IN, "NextAVTransportURI"),
            ("NextURIMetaData", IN, "NextAVTransportURIMetaData"),
        ],
    ),
    (
        "GetMediaInfo",
        &[
            ID,
            ("NrTracks", OUT, "NumberOfTracks"),
            ("MediaDuration", OUT, "CurrentMediaDuration"),
            ("CurrentURI", OUT, "AVTransportURI"),
            ("CurrentURIMetaData", OUT, "AVTransportURIMetaData"),
            ("NextURI", OUT, "NextAVTransportURI"),
            ("NextURIMetaData", OUT, "NextAVTransportURIMetaData"),
            ("PlayMedium", OUT, "PlaybackStorageMedium"),
            ("RecordMedium", OUT, "RecordStorageMedium"),
            ("WriteStatus", OUT, "RecordMediumWriteStatus"),
        ],
    ),
    (
        "GetTransportInfo",
        &[
            ID,
            ("CurrentTransportState", OUT, "TransportState"),
            ("CurrentTransportStatus", OUT, "TransportStatus"),
            ("CurrentSpeed", OUT, "TransportPlaySpeed"),
        ],
    ),
    (
        "GetPositionInfo",
        &[
            ID,
            ("Track", OUT, "CurrentTrack"),
            ("TrackDuration", OUT, "CurrentTrackDuration"),
            ("TrackMetaData", OUT, "CurrentTrackMetaData"),
            ("TrackURI", OUT, "CurrentTrackURI"),
            ("RelTime", OUT, "RelativeTimePosition"),
            ("AbsTime", OUT, "AbsoluteTimePosition"),
            ("RelCount", OUT, "RelativeCounterPosition"),
            ("AbsCount", OUT, "AbsoluteCounterPosition"),
        ],
    ),
    (
        "GetDeviceCapabilities",
        &[
            ID,
            ("PlayMedia", OUT, "PossiblePlaybackStorageMedia"),
            ("RecMedia", OUT, "PossibleRecordStorageMedia"),
            ("RecQualityModes", OUT, "PossibleRecordQualityModes"),
        ],
    ),
    (
        "GetTransportSettings",
        &[
            ID,
            ("PlayMode", OUT, "CurrentPlayMode"),
            ("RecQualityMode", OUT, "CurrentRecordQualityMode"),
        ],
    ),
    ("GetCurrentTransportActions", &[ID, ("Actions", OUT, "CurrentTransportActions")]),
    ("Stop", &[ID]),
    ("Play", &[ID, ("Speed", IN, "TransportPlaySpeed")]),
    ("Pause", &[ID]),
    ("Seek", &[ID, ("Unit", IN, "A_ARG_TYPE_SeekMode"), ("Target", IN, "A_ARG_TYPE_SeekTarget")]),
    ("Next", &[ID]),
    ("Previous", &[ID]),
];

const AV_VARIABLES: &[Variable] = &[
    (
        "TransportState",
        "string",
        false,
        &["STOPPED", "PLAYING", "TRANSITIONING", "PAUSED_PLAYBACK", "NO_MEDIA_PRESENT"],
    ),
    ("TransportStatus", "string", false, &["OK", "ERROR_OCCURRED"]),
    ("PlaybackStorageMedium", "string", false, &["NONE", "NETWORK"]),
    ("RecordStorageMedium", "string", false, &["NOT_IMPLEMENTED"]),
    ("PossiblePlaybackStorageMedia", "string", false, &[]),
    ("PossibleRecordStorageMedia", "string", false, &[]),
    ("CurrentPlayMode", "string", false, &["NORMAL"]),
    ("TransportPlaySpeed", "string", false, &["1"]),
    ("RecordMediumWriteStatus", "string", false, &["NOT_IMPLEMENTED"]),
    ("CurrentRecordQualityMode", "string", false, &["NOT_IMPLEMENTED"]),
    ("PossibleRecordQualityModes", "string", false, &[]),
    ("NumberOfTracks", "ui4", false, &[]),
    ("CurrentTrack", "ui4", false, &[]),
    ("CurrentTrackDuration", "string", false, &[]),
    ("CurrentMediaDuration", "string", false, &[]),
    ("CurrentTrackMetaData", "string", false, &[]),
    ("CurrentTrackURI", "string", false, &[]),
    ("AVTransportURI", "string", false, &[]),
    ("AVTransportURIMetaData", "string", false, &[]),
    ("NextAVTransportURI", "string", false, &[]),
    ("NextAVTransportURIMetaData", "string", false, &[]),
    ("RelativeTimePosition", "string", false, &[]),
    ("AbsoluteTimePosition", "string", false, &[]),
    ("RelativeCounterPosition", "i4", false, &[]),
    ("AbsoluteCounterPosition", "i4", false, &[]),
    ("CurrentTransportActions", "string", false, &[]),
    ("LastChange", "string", true, &[]),
    ("A_ARG_TYPE_SeekMode", "string", false, &["REL_TIME", "ABS_TIME", "TRACK_NR"]),
    ("A_ARG_TYPE_SeekTarget", "string", false, &[]),
    ("A_ARG_TYPE_InstanceID", "ui4", false, &[]),
];

const RC_ACTIONS: &[Action] = &[
    ("ListPresets", &[ID, ("CurrentPresetNameList", OUT, "PresetNameList")]),
    ("SelectPreset", &[ID, ("PresetName", IN, "A_ARG_TYPE_PresetName")]),
    ("GetVolume", &[ID, CHANNEL, ("CurrentVolume", OUT, "Volume")]),
    ("SetVolume", &[ID, CHANNEL, ("DesiredVolume", IN, "Volume")]),
    ("GetMute", &[ID, CHANNEL, ("CurrentMute", OUT, "Mute")]),
    ("SetMute", &[ID, CHANNEL, ("DesiredMute", IN, "Mute")]),
];

const RC_VARIABLES: &[Variable] = &[
    ("PresetNameList", "string", false, &[]),
    ("LastChange", "string", true, &[]),
    ("Volume", "ui2", false, &[]),
    ("Mute", "boolean", false, &[]),
    ("A_ARG_TYPE_Channel", "string", false, &["Master"]),
    ("A_ARG_TYPE_InstanceID", "ui4", false, &[]),
    ("A_ARG_TYPE_PresetName", "string", false, &["FactoryDefaults"]),
];

const CM_ACTIONS: &[Action] = &[
    (
        "GetProtocolInfo",
        &[("Source", OUT, "SourceProtocolInfo"), ("Sink", OUT, "SinkProtocolInfo")],
    ),
    ("GetCurrentConnectionIDs", &[("ConnectionIDs", OUT, "CurrentConnectionIDs")]),
    (
        "GetCurrentConnectionInfo",
        &[
            ("ConnectionID", IN, "A_ARG_TYPE_ConnectionID"),
            ("RcsID", OUT, "A_ARG_TYPE_RcsID"),
            ("AVTransportID", OUT, "A_ARG_TYPE_AVTransportID"),
            ("ProtocolInfo", OUT, "A_ARG_TYPE_ProtocolInfo"),
            ("PeerConnectionManager", OUT, "A_ARG_TYPE_ConnectionManager"),
            ("PeerConnectionID", OUT, "A_ARG_TYPE_ConnectionID"),
            ("Direction", OUT, "A_ARG_TYPE_Direction"),
            ("Status", OUT, "A_ARG_TYPE_ConnectionStatus"),
        ],
    ),
];

const CM_VARIABLES: &[Variable] = &[
    ("SourceProtocolInfo", "string", true, &[]),
    ("SinkProtocolInfo", "string", true, &[]),
    ("CurrentConnectionIDs", "string", true, &[]),
    (
        "A_ARG_TYPE_ConnectionStatus",
        "string",
        false,
        &["OK", "ContentFormatMismatch", "InsufficientBandwidth", "UnreliableChannel", "Unknown"],
    ),
    ("A_ARG_TYPE_ConnectionManager", "string", false, &[]),
    ("A_ARG_TYPE_Direction", "string", false, &["Input", "Output"]),
    ("A_ARG_TYPE_ProtocolInfo", "string", false, &[]),
    ("A_ARG_TYPE_ConnectionID", "i4", false, &[]),
    ("A_ARG_TYPE_AVTransportID", "i4", false, &[]),
    ("A_ARG_TYPE_RcsID", "i4", false, &[]),
];

const fn tables(service: Service) -> (&'static [Action], &'static [Variable]) {
    match service {
        Service::AvTransport => (AV_ACTIONS, AV_VARIABLES),
        Service::RenderingControl => (RC_ACTIONS, RC_VARIABLES),
        Service::ConnectionManager => (CM_ACTIONS, CM_VARIABLES),
    }
}

/// The service's SCPD document.
pub fn scpd(service: Service) -> String {
    let (actions, variables) = tables(service);
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<scpd xmlns=\"urn:schemas-upnp-org:service-1-0\">\
         <specVersion><major>1</major><minor>0</minor></specVersion><actionList>",
    );
    for (name, arguments) in actions {
        let _ = write!(out, "<action><name>{name}</name><argumentList>");
        for (argument, input, variable) in *arguments {
            let direction = if *input { "in" } else { "out" };
            let _ = write!(
                out,
                "<argument><name>{argument}</name><direction>{direction}</direction>\
                 <relatedStateVariable>{variable}</relatedStateVariable></argument>"
            );
        }
        out.push_str("</argumentList></action>");
    }
    out.push_str("</actionList><serviceStateTable>");
    for (name, kind, evented, allowed) in variables {
        let evented = if *evented { "yes" } else { "no" };
        let _ = write!(out, "<stateVariable sendEvents=\"{evented}\"><name>{name}</name><dataType>{kind}</dataType>");
        if !allowed.is_empty() {
            out.push_str("<allowedValueList>");
            for value in *allowed {
                let _ = write!(out, "<allowedValue>{value}</allowedValue>");
            }
            out.push_str("</allowedValueList>");
        }
        if *name == "Volume" {
            out.push_str(
                "<allowedValueRange><minimum>0</minimum><maximum>100</maximum><step>1</step></allowedValueRange>",
            );
        }
        out.push_str("</stateVariable>");
    }
    out.push_str("</serviceStateTable></scpd>");
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct UpnpError(pub u16, pub &'static str);

const INVALID_ACTION: UpnpError = UpnpError(401, "Invalid Action");
const INVALID_ARGS: UpnpError = UpnpError(402, "Invalid Args");

impl From<Failure> for UpnpError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::TransitionNotAvailable => Self(701, "Transition not available"),
            Failure::IllegalSeekTarget => Self(711, "Illegal seek target"),
            Failure::Unresponsive => Self(501, "Action Failed"),
        }
    }
}

type Results = Vec<(&'static str, String)>;

pub struct Actions {
    pub shared: Arc<Shared>,
    pub engine: Remote,
}

impl Actions {
    /// Runs the action in a SOAP request. Returns the HTTP status and the
    /// SOAP answer.
    pub fn soap(&self, service: Service, action: &str, body: &str) -> (u16, String) {
        let result = arguments(action, body).and_then(|args| self.run(service, action, &args));
        match result {
            Ok(results) => {
                let mut out = String::new();
                for (name, value) in results {
                    let _ = write!(out, "<{name}>{}</{name}>", escape(&value));
                }
                let urn = service.urn();
                (200, envelope(&format!("<u:{action}Response xmlns:u=\"{urn}\">{out}</u:{action}Response>")))
            }
            Err(UpnpError(code, text)) => {
                log::debug!("{action} failed: {code} {text}");
                let fault = format!(
                    "<s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail>\
                     <UPnPError xmlns=\"urn:schemas-upnp-org:control-1-0\"><errorCode>{code}</errorCode>\
                     <errorDescription>{text}</errorDescription></UPnPError></detail></s:Fault>"
                );
                (500, envelope(&fault))
            }
        }
    }

    fn run(&self, service: Service, action: &str, args: &Arguments) -> Result<Results, UpnpError> {
        if service != Service::ConnectionManager && args.get("InstanceID")?.trim() != "0" {
            return Err(UpnpError(718, "Invalid InstanceID"));
        }
        match service {
            Service::AvTransport => self.av_transport(action, args),
            Service::RenderingControl => self.rendering_control(action, args),
            Service::ConnectionManager => connection_manager(action, args),
        }
    }

    fn av_transport(&self, action: &str, args: &Arguments) -> Result<Results, UpnpError> {
        let command = match action {
            "SetAVTransportURI" => Command::SetMedia(media(args, "CurrentURI", "CurrentURIMetaData")?),
            "SetNextAVTransportURI" => {
                let next = media(args, "NextURI", "NextURIMetaData")?;
                Command::SetNext((!next.uri.is_empty()).then_some(next))
            }
            "Play" => Command::Play,
            "Pause" => Command::Pause,
            "Stop" => Command::Stop,
            "Next" => Command::Next,
            "Previous" => Command::Previous,
            "Seek" => match (args.get("Unit")?.trim(), args.get("Target")?.trim()) {
                ("REL_TIME" | "ABS_TIME", target) => {
                    Command::Seek(parse_time(target).ok_or(UpnpError(711, "Illegal seek target"))?)
                }
                // There is one track.
                ("TRACK_NR", "0" | "1") => Command::Seek(0),
                ("TRACK_NR", _) => return Err(UpnpError(711, "Illegal seek target")),
                _ => return Err(UpnpError(710, "Seek mode not supported")),
            },
            _ => return av_query(action, &self.shared.snapshot()),
        };
        self.engine.call(command)?;
        Ok(Vec::new())
    }

    fn rendering_control(&self, action: &str, args: &Arguments) -> Result<Results, UpnpError> {
        match action {
            "GetVolume" => Ok(vec![("CurrentVolume", self.shared.lock().volume.to_string())]),
            "GetMute" => Ok(vec![("CurrentMute", u8::from(self.shared.lock().mute).to_string())]),
            "SetVolume" => {
                let volume: u16 = args.get("DesiredVolume")?.trim().parse().map_err(|_| INVALID_ARGS)?;
                let percent = u8::try_from(volume.min(100)).unwrap_or(100);
                self.engine.call(Command::Volume(percent))?;
                Ok(Vec::new())
            }
            "SetMute" => {
                let mute = match args.get("DesiredMute")?.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" => true,
                    "0" | "false" | "no" => false,
                    _ => return Err(INVALID_ARGS),
                };
                self.engine.call(Command::Mute(mute))?;
                Ok(Vec::new())
            }
            "ListPresets" => Ok(vec![("CurrentPresetNameList", "FactoryDefaults".into())]),
            "SelectPreset" => Ok(Vec::new()),
            _ => Err(INVALID_ACTION),
        }
    }
}

/// Only http(s): the renderer must not open files or other local things
/// for whoever is on the network.
fn media(args: &Arguments, uri: &str, metadata: &str) -> Result<Media, UpnpError> {
    let uri = args.get(uri)?.trim().to_string();
    let scheme = uri.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    if !uri.is_empty() && !matches!(scheme.as_deref(), Some("http" | "https")) {
        return Err(UpnpError(716, "Resource not found"));
    }
    Ok(Media {
        uri,
        metadata: args.get(metadata).unwrap_or_default().to_string(),
    })
}

fn time_or_zero(ms: Option<u64>) -> String {
    format_time(ms.unwrap_or(0))
}

fn transport_actions(state: &State) -> &'static str {
    match state.transport {
        Transport::NoMedia => "",
        Transport::Stopped => "Play",
        Transport::Paused => "Play,Stop,Seek,Next,Previous",
        Transport::Playing | Transport::Transitioning => "Pause,Stop,Seek,Next,Previous",
    }
}

const fn status(state: &State) -> &'static str {
    if state.failed { "ERROR_OCCURRED" } else { "OK" }
}

fn track_count(state: &State) -> String {
    u8::from(state.transport != Transport::NoMedia).to_string()
}

fn av_query(action: &str, s: &State) -> Result<Results, UpnpError> {
    const NOT_IMPLEMENTED: &str = "NOT_IMPLEMENTED";
    let next = s.next.clone().unwrap_or_default();
    Ok(match action {
        "GetMediaInfo" => vec![
            ("NrTracks", track_count(s)),
            ("MediaDuration", time_or_zero(s.duration_ms)),
            ("CurrentURI", s.media.uri.clone()),
            ("CurrentURIMetaData", s.media.metadata.clone()),
            ("NextURI", next.uri),
            ("NextURIMetaData", next.metadata),
            ("PlayMedium", if s.transport == Transport::NoMedia { "NONE" } else { "NETWORK" }.into()),
            ("RecordMedium", NOT_IMPLEMENTED.into()),
            ("WriteStatus", NOT_IMPLEMENTED.into()),
        ],
        "GetTransportInfo" => vec![
            ("CurrentTransportState", s.transport.as_str().into()),
            ("CurrentTransportStatus", status(s).into()),
            ("CurrentSpeed", "1".into()),
        ],
        "GetPositionInfo" => vec![
            ("Track", track_count(s)),
            ("TrackDuration", time_or_zero(s.duration_ms)),
            ("TrackMetaData", s.media.metadata.clone()),
            ("TrackURI", s.media.uri.clone()),
            ("RelTime", format_time(s.position_ms)),
            ("AbsTime", format_time(s.position_ms)),
            ("RelCount", i32::MAX.to_string()),
            ("AbsCount", i32::MAX.to_string()),
        ],
        "GetDeviceCapabilities" => vec![
            ("PlayMedia", "NETWORK".into()),
            ("RecMedia", NOT_IMPLEMENTED.into()),
            ("RecQualityModes", NOT_IMPLEMENTED.into()),
        ],
        "GetTransportSettings" => vec![("PlayMode", "NORMAL".into()), ("RecQualityMode", NOT_IMPLEMENTED.into())],
        "GetCurrentTransportActions" => vec![("Actions", transport_actions(s).into())],
        _ => return Err(INVALID_ACTION),
    })
}

fn connection_manager(action: &str, args: &Arguments) -> Result<Results, UpnpError> {
    Ok(match action {
        "GetProtocolInfo" => vec![("Source", String::new()), ("Sink", sink_protocols())],
        "GetCurrentConnectionIDs" => vec![("ConnectionIDs", "0".into())],
        "GetCurrentConnectionInfo" => {
            if args.get("ConnectionID")?.trim() != "0" {
                return Err(UpnpError(706, "Invalid connection reference"));
            }
            vec![
                ("RcsID", "0".into()),
                ("AVTransportID", "0".into()),
                ("ProtocolInfo", String::new()),
                ("PeerConnectionManager", String::new()),
                ("PeerConnectionID", "-1".into()),
                ("Direction", "Input".into()),
                ("Status", "OK".into()),
            ]
        }
        _ => return Err(INVALID_ACTION),
    })
}

/// What subscribers of a service are told: name, value. `AVTransport` and
/// `RenderingControl` send these inside `LastChange`.
pub fn evented(service: Service, s: &State) -> Vec<(&'static str, String)> {
    let next = s.next.clone().unwrap_or_default();
    match service {
        Service::AvTransport => vec![
            ("TransportState", s.transport.as_str().into()),
            ("TransportStatus", status(s).into()),
            ("TransportPlaySpeed", "1".into()),
            ("CurrentPlayMode", "NORMAL".into()),
            ("NumberOfTracks", track_count(s)),
            ("CurrentTrack", track_count(s)),
            ("CurrentTrackDuration", time_or_zero(s.duration_ms)),
            ("CurrentMediaDuration", time_or_zero(s.duration_ms)),
            ("CurrentTrackURI", s.media.uri.clone()),
            ("CurrentTrackMetaData", s.media.metadata.clone()),
            ("AVTransportURI", s.media.uri.clone()),
            ("AVTransportURIMetaData", s.media.metadata.clone()),
            ("NextAVTransportURI", next.uri),
            ("NextAVTransportURIMetaData", next.metadata),
            ("CurrentTransportActions", transport_actions(s).into()),
        ],
        Service::RenderingControl => vec![("Volume", s.volume.to_string()), ("Mute", u8::from(s.mute).to_string())],
        Service::ConnectionManager => vec![
            ("SourceProtocolInfo", String::new()),
            ("SinkProtocolInfo", sink_protocols()),
            ("CurrentConnectionIDs", "0".into()),
        ],
    }
}

/// The body of an event message.
pub fn property_set(service: Service, values: &[(&'static str, String)]) -> String {
    let mut properties = String::new();
    if service == Service::ConnectionManager {
        for (name, value) in values {
            let _ = write!(properties, "<e:property><{name}>{}</{name}></e:property>", escape(value));
        }
    } else {
        let (schema, channel) = match service {
            Service::RenderingControl => ("RCS", " channel=\"Master\""),
            _ => ("AVT", ""),
        };
        let mut change = format!("<Event xmlns=\"urn:schemas-upnp-org:metadata-1-0/{schema}/\"><InstanceID val=\"0\">");
        for (name, value) in values {
            let _ = write!(change, "<{name}{channel} val=\"{}\"/>", escape(value));
        }
        change.push_str("</InstanceID></Event>");
        let _ = write!(properties, "<e:property><LastChange>{}</LastChange></e:property>", escape(&change));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <e:propertyset xmlns:e=\"urn:schemas-upnp-org:event-1-0\">{properties}</e:propertyset>"
    )
}

fn envelope(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>{body}</s:Body></s:Envelope>"
    )
}

#[derive(Debug)]
struct Arguments(Vec<(String, String)>);

impl Arguments {
    fn get(&self, name: &str) -> Result<&str, UpnpError> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str()).ok_or(INVALID_ARGS)
    }
}

fn arguments(action: &str, body: &str) -> Result<Arguments, UpnpError> {
    let doc = Document::parse(body.trim_matches(['\0', '\u{feff}', ' ', '\r', '\n'])).map_err(|_| INVALID_ARGS)?;
    let element = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == action)
        .ok_or(INVALID_ACTION)?;
    let text = |n: roxmltree::Node| n.children().filter_map(|c| c.text()).collect::<String>();
    Ok(Arguments(
        element
            .children()
            .filter(roxmltree::Node::is_element)
            .map(|n| (n.tag_name().name().to_string(), text(n)))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(service: Service, action: &str, args: &str) -> String {
        envelope(&format!("<u:{action} xmlns:u=\"{}\">{args}</u:{action}>", service.urn()))
    }

    fn actions() -> Actions {
        let (changed, _) = std::sync::mpsc::channel();
        let (engine, requests) = crate::engine::channel();
        drop(requests);
        Actions {
            shared: Arc::new(Shared::new(changed)),
            engine,
        }
    }

    #[test]
    fn descriptions_are_consistent() {
        assert!(Document::parse(&description("A & <B>", "x")).is_ok());
        for service in Service::ALL {
            let xml = scpd(service);
            let doc = Document::parse(&xml).unwrap();
            assert_eq!(doc.root_element().tag_name().name(), "scpd");
            let (actions, variables) = tables(service);
            for (action, arguments) in actions {
                for (_, _, variable) in *arguments {
                    assert!(variables.iter().any(|v| v.0 == *variable), "{action}: {variable}");
                }
            }
        }
    }

    /// Queries answer exactly the declared out arguments, in order.
    #[test]
    fn answers_match_the_description() {
        let a = actions();
        for service in Service::ALL {
            for (action, arguments) in tables(service).0 {
                let declared: Vec<_> = arguments.iter().filter(|x| !x.1).map(|x| x.0).collect();
                if declared.is_empty() {
                    continue;
                }
                let args = "<InstanceID>0</InstanceID><Channel>Master</Channel><ConnectionID>0</ConnectionID>";
                let (status, xml) = a.soap(service, action, &request(service, action, args));
                assert_eq!(status, 200, "{action}: {xml}");
                let doc = Document::parse(&xml).unwrap();
                let response = doc.descendants().find(|n| n.tag_name().name() == format!("{action}Response")).unwrap();
                let names: Vec<_> = response.children().map(|n| n.tag_name().name()).collect();
                assert_eq!(names, declared, "{action}");
            }
        }
    }

    #[test]
    fn errors() {
        let a = actions();
        let run = |action: &str, args: &str| a.soap(Service::AvTransport, action, &request(Service::AvTransport, action, args));
        let has = |(status, xml): (u16, String), code: &str| {
            assert_eq!(status, 500);
            assert!(xml.contains(&format!("<errorCode>{code}</errorCode>")), "{xml}");
        };
        has(run("Play", "<InstanceID>1</InstanceID>"), "718");
        has(run("Play", ""), "402");
        has(run("Record", "<InstanceID>0</InstanceID>"), "401");
        has(run("Seek", "<InstanceID>0</InstanceID><Unit>X</Unit><Target>1</Target>"), "710");
        has(
            run("SetAVTransportURI", "<InstanceID>0</InstanceID><CurrentURI>file:///etc/passwd</CurrentURI>"),
            "716",
        );
        assert_eq!(a.soap(Service::AvTransport, "Play", "junk").0, 500);
    }

    #[test]
    fn last_change_nests_escaped_metadata() {
        let s = State {
            media: Media {
                uri: "http://h/a?b=1&c=2".into(),
                metadata: "<DIDL-Lite><x a=\"1\"/></DIDL-Lite>".into(),
            },
            ..State::default()
        };
        let xml = property_set(Service::AvTransport, &evented(Service::AvTransport, &s));
        let doc = Document::parse(&xml).unwrap();
        let change = doc.descendants().find(|n| n.tag_name().name() == "LastChange").unwrap().text().unwrap();
        let change = Document::parse(change).unwrap();
        let value = |name: &str| {
            let node = change.descendants().find(|n| n.tag_name().name() == name).unwrap();
            node.attribute("val").unwrap().to_string()
        };
        assert_eq!(value("CurrentTrackURI"), s.media.uri);
        assert_eq!(value("CurrentTrackMetaData"), s.media.metadata);
    }
}
