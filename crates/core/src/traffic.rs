use std::collections::HashMap;
use std::time::Duration;

use livekit::rtc_engine::SessionStats;
use livekit::webrtc::stats::RtcStats;
use livekit::{ConnectionState, Room};
use parking_lot::Mutex;

use crate::State;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(3);
const FINAL_SAMPLE_TIMEOUT: Duration = Duration::from_millis(200);

/// Bytes sent and received on one connection to the call.
#[derive(Clone, Debug, Default)]
pub struct Traffic {
    /// LiveKit's ID for this running instance of the room.
    pub room_sid: Option<String>,
    pub sent_bytes: u64,
    pub received_bytes: u64,
}

#[derive(Default)]
pub(super) struct Meter {
    previous: Vec<Traffic>,
    current: Option<Traffic>,
    publisher: HashMap<String, Counters>,
    subscriber: HashMap<String, Counters>,
}

struct Counters {
    sent: u64,
    received: u64,
    certificate: String,
}

impl Meter {
    pub(super) fn records(&self) -> impl Iterator<Item = &Traffic> {
        self.previous.iter().chain(self.current.as_ref())
    }

    pub(super) fn new_connection(&mut self, room_sid: Option<String>) {
        self.previous.extend(self.current.replace(Traffic {
            room_sid,
            ..Default::default()
        }));
        self.publisher.clear();
        self.subscriber.clear();
    }

    pub(super) fn backfill_room_sid(&mut self, room: &Room) {
        if let Some(record) = self
            .current
            .as_mut()
            .filter(|record| record.room_sid.is_none())
        {
            record.room_sid = room.maybe_sid().map(Into::into);
        }
    }

    fn observe(&mut self, room_sid: Option<String>, stats: SessionStats) {
        if let Some(sid) = room_sid {
            let current_sid = &mut self.current.get_or_insert_with(Default::default).room_sid;
            if current_sid.as_ref().is_some_and(|current| current != &sid) {
                self.new_connection(Some(sid));
            } else {
                *current_sid = Some(sid);
            }
        }
        let record = self.current.get_or_insert_with(Default::default);
        // Use the local transport counters once. RTP and candidate-pair
        // stats can describe the same traffic and would count it again.
        for (report, previous) in [
            (stats.publisher_stats, &mut self.publisher),
            (stats.subscriber_stats, &mut self.subscriber),
        ] {
            for stat in report {
                let RtcStats::Transport(stat) = stat else {
                    continue;
                };
                let mut current = Counters {
                    sent: stat.transport.bytes_sent,
                    received: stat.transport.bytes_received,
                    certificate: stat.transport.local_certificate_id,
                };
                let mut sent = current.sent;
                let mut received = current.received;
                if let Some(last) = previous.get(&stat.rtc.id) {
                    // A replaced peer connection can reuse a transport ID
                    // but has a new DTLS certificate. An ICE path switch
                    // keeps the certificate and the counters.
                    if current.certificate.is_empty() {
                        current.certificate.clone_from(&last.certificate);
                    }
                    if last.certificate.is_empty() || last.certificate == current.certificate {
                        sent = sent.checked_sub(last.sent).unwrap_or(sent);
                        received = received.checked_sub(last.received).unwrap_or(received);
                    }
                }
                record.sent_bytes += sent;
                record.received_bytes += received;
                previous.insert(stat.rtc.id, current);
            }
        }
    }
}

pub(super) async fn sample(room: &Room, state: &Mutex<State>, connection: u64) {
    let enabled = state.lock().traffic.is_some();
    if !enabled {
        std::future::pending::<()>().await;
    }

    let mut timer = tokio::time::interval(SAMPLE_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        if state.lock().connection != connection {
            return;
        }
        if room.connection_state() != ConnectionState::Connected {
            continue;
        }
        sample_once(room, state, connection, SAMPLE_INTERVAL).await;
    }
}

pub(super) async fn finish(room: &Room, state: &Mutex<State>, connection: u64) {
    {
        let mut s = state.lock();
        if s.connection != connection {
            return;
        }
        let Some(traffic) = &mut s.traffic else {
            return;
        };
        traffic.backfill_room_sid(room);
    }
    sample_once(room, state, connection, FINAL_SAMPLE_TIMEOUT).await;
}

async fn sample_once(room: &Room, state: &Mutex<State>, connection: u64, timeout: Duration) {
    let status = room.connection_state();
    if status == ConnectionState::Reconnecting {
        return;
    }
    let room_sid = room.maybe_sid();
    let Ok(Ok(stats)) = tokio::time::timeout(timeout, room.get_stats()).await else {
        return;
    };
    // On a restart the new SID can arrive before its peer connections are ready.
    if room.connection_state() != status || room.maybe_sid() != room_sid {
        return;
    }
    let mut s = state.lock();
    if s.connection == connection
        && let Some(traffic) = &mut s.traffic
    {
        traffic.observe(room_sid.map(Into::into), stats);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use livekit::webrtc::stats::{TransportStats, dictionaries};

    fn transport(sent: u64, received: u64, certificate: &str) -> RtcStats {
        RtcStats::Transport(TransportStats {
            rtc: dictionaries::RtcStats {
                id: "transport-1".into(),
                ..Default::default()
            },
            transport: dictionaries::TransportStats {
                bytes_sent: sent,
                bytes_received: received,
                local_certificate_id: certificate.into(),
                ..Default::default()
            },
        })
    }

    #[test]
    fn counts_local_traffic_once_across_both_peer_connections() {
        let mut meter = Meter::default();
        assert_eq!(meter.records().count(), 0);
        meter.observe(
            None,
            SessionStats {
                publisher_stats: vec![transport(40, 10, "publisher")],
                subscriber_stats: vec![transport(5, 80, "subscriber")],
            },
        );
        assert_eq!(traffic_rows(&meter), [(None, 45, 90)]);
        meter.observe(
            Some("RM_active".into()),
            SessionStats {
                publisher_stats: vec![transport(55, 10, "publisher")],
                subscriber_stats: vec![transport(5, 95, "subscriber")],
            },
        );
        assert_eq!(traffic_rows(&meter), [(Some("RM_active"), 60, 105)]);
    }

    #[test]
    fn preserves_total_when_a_connection_or_its_counters_are_replaced() {
        let mut meter = Meter::default();
        for (sent, received, certificate) in [
            (10, 30, ""),
            (20, 40, "first"),
            // Even a new connection that's already busier starts at zero.
            (30, 50, "second"),
            (5, 10, "second"),
        ] {
            meter.observe(
                Some("RM_active".into()),
                SessionStats {
                    publisher_stats: vec![transport(sent, received, certificate)],
                    subscriber_stats: vec![],
                },
            );
        }
        meter.new_connection(Some("RM_active".into()));
        meter.observe(
            Some("RM_active".into()),
            SessionStats {
                publisher_stats: vec![transport(20, 20, "second")],
                subscriber_stats: vec![],
            },
        );
        meter.observe(
            Some("RM_new".into()),
            SessionStats {
                publisher_stats: vec![transport(25, 30, "third")],
                subscriber_stats: vec![],
            },
        );
        assert_eq!(
            traffic_rows(&meter),
            [
                (Some("RM_active"), 55, 100),
                (Some("RM_active"), 20, 20),
                (Some("RM_new"), 25, 30),
            ]
        );
    }

    fn traffic_rows(meter: &Meter) -> Vec<(Option<&str>, u64, u64)> {
        meter
            .records()
            .map(|record| {
                (
                    record.room_sid.as_deref(),
                    record.sent_bytes,
                    record.received_bytes,
                )
            })
            .collect()
    }
}
