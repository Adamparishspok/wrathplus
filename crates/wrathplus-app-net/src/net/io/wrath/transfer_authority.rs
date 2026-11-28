use super::*;
use wrathplus_protocol::wrath_transfer::{Packet, Token};

impl MovementAuthorityHandle {
    /// Called by the reader before publishing the transfer. Serialize against socket writes.
    pub(super) fn observe_transfer(&self, packet: &Packet) -> Result<Option<Token>> {
        let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.epoch != self.epoch || state.self_guid != self.self_guid {
            bail!("stale Wrath transfer reader");
        }
        match packet {
            Packet::Pending { transport, .. } => {
                state.transfer_transport = transport.is_some();
                state.transfer_ack = None;
            }
            Packet::NewWorld { .. } => {
                // Transport is deliberately sticky until Pending/Aborted: a direct NEW_WORLD
                // after a boat transfer cannot establish a reviewed on-foot pose.
                state.transfer_sequence = state
                    .transfer_sequence
                    .checked_add(1)
                    .ok_or_else(|| anyhow!("Wrath transfer sequence exhausted"))?;
                state.transfer_ack = Some(Token {
                    epoch: self.epoch,
                    sequence: state.transfer_sequence,
                });
            }
            Packet::Aborted { .. } => {
                // An abort is not permission to resume from a cached pre-transfer pose.
                state.transfer_ack = None;
                state.transfer_transport = false;
            }
        }
        state.self_created = false;
        state.self_control = false;
        state.control_decided = false;
        state.ground_pose = None;
        state.taxi_spline = None;
        let revoked: Vec<_> = state.pending_orders.drain(..).collect();
        state.revoked_orders.extend(revoked);
        let extra = state.revoked_orders.len().saturating_sub(64); // the writer holds far fewer
        state.revoked_orders.drain(..extra);
        state.last_order_counter = None;
        state.rooted = false;
        state.transfer_waiting = true;
        if let Packet::NewWorld {
            position,
            orientation,
            ..
        } = packet
        {
            if !position
                .iter()
                .chain(std::iter::once(orientation))
                .all(|v| v.is_finite())
            {
                state.transfer_ack = None;
                bail!("nonfinite Wrath NEW_WORLD pose");
            }
        }
        Ok(state.transfer_ack)
    }

    /// Admission occurs after revocation and before any App-visible event.
    pub(super) fn publish_transfer(
        &self,
        packet: Packet,
        publish: impl FnOnce(SessionEvent) -> Result<()>,
    ) -> Result<()> {
        let token = self.observe_transfer(&packet)?;
        publish(SessionEvent::WrathTransfer { packet, token })
    }

    pub(super) fn send_worldport_ack(
        &self,
        token: Token,
        send: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.epoch != self.epoch
            || state.self_guid != self.self_guid
            || token.epoch != self.epoch
            || state.transfer_ack != Some(token)
        {
            return Ok(());
        }
        // Consume even if the socket fails; that session will be retired. Never grant control.
        state.transfer_ack = None;
        send()?;
        state.transfer_waiting = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn port() -> Packet {
        Packet::NewWorld {
            map_id: 1,
            position: [0.0; 3],
            orientation: 0.0,
        }
    }
    #[test]
    fn nonfinite_destinations_revoke_before_admission_without_app_emission() {
        for component in 0..4 {
            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let shared = Arc::new(MovementAuthority::default());
                let authority = shared.install(4, 7);
                self_create(&authority);
                let old = authority.observe_transfer(&port()).unwrap().unwrap();
                let mut pose = [0.0; 4];
                pose[component] = value;
                let packet = Packet::NewWorld {
                    map_id: 1,
                    position: [pose[0], pose[1], pose[2]],
                    orientation: pose[3],
                };
                let mut emitted = false;
                assert!(authority
                    .publish_transfer(packet, |_| {
                        emitted = true;
                        Ok(())
                    })
                    .is_err());
                assert!(!emitted);
                authority
                    .send_worldport_ack(old, || panic!("retired token"))
                    .unwrap();
                self_create(&authority);
                assert!(authority.with_movement_send(|| ()).is_none());
                let state = shared.state.lock().unwrap();
                assert!(state.transfer_waiting);
                assert!(state.ground_pose.is_none());
                assert!(state.transfer_ack.is_none());
            }
        }
    }

    #[test]
    fn failed_ack_consumes_token_but_keeps_barrier_closed() {
        let shared = Arc::new(MovementAuthority::default());
        let authority = shared.install(4, 7);
        let token = authority.observe_transfer(&port()).unwrap().unwrap();
        assert!(authority
            .send_worldport_ack(token, || Err(anyhow!("socket failed")))
            .is_err());
        self_create(&authority);
        assert!(authority.with_movement_send(|| ()).is_none());
        authority
            .send_worldport_ack(token, || panic!("retry sent twice"))
            .unwrap();
        let state = shared.state.lock().unwrap();
        assert!(state.transfer_waiting);
        assert!(!state.self_created);
    }

    #[test]
    fn an_order_revoked_by_a_far_teleport_is_dropped_not_fatal() {
        // Session 12: a .go far teleport (or ResetInstances) cleared the FIFO while the writer still
        // held the order's ACK; sending it then disconnected ("mover-order ACK did not match").
        use wrathplus_protocol::wrath_authority::SpeedOrderKind;
        let shared = Arc::new(MovementAuthority::default());
        let authority = shared.install(4, 7);
        self_create(&authority);
        let speed = MoverOrder::Speed {
            kind: SpeedOrderKind::Run,
            mover_guid: 7,
            counter: 3,
            speed: 9.0,
        };
        let root = ForceRootOrder {
            mover_guid: 7,
            counter: 4,
        };
        authority.raise_mover_barrier(speed).unwrap();
        authority.raise_root_barrier(root, true).unwrap();
        authority.observe_transfer(&port()).unwrap();
        let sent = std::cell::Cell::new(false);
        assert!(matches!(
            authority
                .send_mover_ack(speed, 1, |_, _| {
                    sent.set(true);
                    Ok(())
                })
                .unwrap(),
            UnsetAckResult::Stale
        ));
        assert!(matches!(
            authority
                .send_root_ack(root, true, 2, |_, _| {
                    sent.set(true);
                    Ok(())
                })
                .unwrap(),
            UnsetAckResult::Stale
        ));
        assert!(!sent.get());
        // Dropped once: a second ACK for it is a duplicate, still fatal.
        assert!(authority.send_mover_ack(speed, 3, |_, _| Ok(())).is_err());
        // A still-queued order out of turn stays a protocol fault.
        let shared = Arc::new(MovementAuthority::default());
        let authority = shared.install(5, 7);
        self_create(&authority);
        authority.raise_mover_barrier(speed).unwrap();
        let next = MoverOrder::Speed {
            kind: SpeedOrderKind::Run,
            mover_guid: 7,
            counter: 4,
            speed: 7.0,
        };
        authority.raise_mover_barrier(next).unwrap();
        assert!(authority.send_mover_ack(next, 1, |_, _| Ok(())).is_err());
    }

    fn self_create(authority: &MovementAuthorityHandle) {
        authority
            .observe_self_create(
                7,
                &MovementPosition::Stationary(wrathplus_protocol::wrath_gameplay::Position {
                    x: 1.0,
                    y: 2.0,
                    z: 3.0,
                    orientation: 0.0,
                }),
            )
            .unwrap();
    }

    #[test]
    fn ack_does_not_restore_authority_but_fresh_self_create_does() {
        let shared = Arc::new(MovementAuthority::default());
        let authority = shared.install(4, 7);
        self_create(&authority);
        assert!(authority.with_movement_send(|| ()).is_some());
        let token = authority.observe_transfer(&port()).unwrap().unwrap();
        self_create(&authority); // pre-ACK creates cannot pay the barrier
        assert!(authority.with_movement_send(|| ()).is_none());
        authority.send_worldport_ack(token, || Ok(())).unwrap();
        assert!(authority.with_movement_send(|| ()).is_none());
        self_create(&authority);
        assert!(authority.with_movement_send(|| ()).is_some());
    }

    #[test]
    fn transport_create_and_ack_never_grant_on_foot_authority() {
        let shared = Arc::new(MovementAuthority::default());
        let authority = shared.install(4, 7);
        self_create(&authority);
        authority
            .observe_transfer(&Packet::Pending {
                map_id: 1,
                transport: Some(wrathplus_protocol::wrath_transfer::Transport {
                    entry: 99,
                    source_map: 0,
                }),
            })
            .unwrap();
        let token = authority.observe_transfer(&port()).unwrap().unwrap();
        authority.send_worldport_ack(token, || Ok(())).unwrap();
        self_create(&authority);
        assert!(authority.with_movement_send(|| ()).is_none());
        assert!(shared.state.lock().unwrap().ground_pose.is_none());
    }

    #[test]
    fn transport_post_ack_self_create_restores_full_passenger_pose_and_order_ack() {
        use wrathplus_protocol::wrath_gameplay::{MovementInfo, Position, TransportInfo};
        let shared = Arc::new(MovementAuthority::default());
        let authority = shared.install(4, 7);
        self_create(&authority);
        authority
            .observe_transfer(&Packet::Pending {
                map_id: 0,
                transport: Some(wrathplus_protocol::wrath_transfer::Transport {
                    entry: 176081,
                    source_map: 369,
                }),
            })
            .unwrap();
        let token = authority.observe_transfer(&port()).unwrap().unwrap();
        let movement = MovementPosition::Living(MovementInfo {
            flags: wrath_ground::MOVE_ON_TRANSPORT,
            flags2: 0,
            timestamp: 1,
            position: Position {
                x: -4838.95,
                y: -1318.46,
                z: 501.868,
                orientation: 1.42372,
            },
            transport: Some(TransportInfo {
                guid: 0x1FC0_0000_0000_0042,
                position: Position {
                    x: 0.3486,
                    y: -2.3648,
                    z: -10.4624,
                    orientation: 2.30331,
                },
                time: 1,
                seat: -1,
                time2: None,
            }),
            pitch: None,
            fall_time: 0,
            jump: None,
            spline_elevation: None,
        });
        authority.observe_self_create(7, &movement).unwrap();
        assert!(shared.state.lock().unwrap().ground_pose.is_none());
        authority.send_worldport_ack(token, || Ok(())).unwrap();
        let order = UnsetCanFlyOrder {
            mover_guid: 7,
            counter: 1,
        };
        authority.raise_unset_barrier(order).unwrap();
        assert_eq!(
            authority
                .send_unset_ack(order, 2, |_| panic!("no fresh pose"))
                .unwrap(),
            UnsetAckResult::PendingSelfPose
        );
        authority.observe_self_create(7, &movement).unwrap();
        let mut ack = Vec::new();
        assert_eq!(
            authority
                .send_unset_ack(order, 2, |body| {
                    ack = body.to_vec();
                    Ok(())
                })
                .unwrap(),
            UnsetAckResult::Sent
        );
        assert!(!ack.is_empty());
        assert!(authority.with_movement_send(|| ()).is_some());
        let pose = shared.state.lock().unwrap().ground_pose.unwrap();
        assert_eq!(pose.position, [-4838.95, -1318.46, 501.868]);
        assert_eq!(
            pose.transport.unwrap().position,
            [0.3486, -2.3648, -10.4624]
        );
    }

    #[test]
    fn double_new_world_rejects_delayed_ack_and_consumes_current_once() {
        let shared = Arc::new(MovementAuthority {
            state: Mutex::new(Default::default()),
        });
        let authority = shared.install(4, 7);
        let old = authority.observe_transfer(&port()).unwrap().unwrap();
        let current = authority.observe_transfer(&port()).unwrap().unwrap();
        assert!(current.sequence > old.sequence);
        let mut sends = 0;
        authority
            .send_worldport_ack(old, || {
                sends += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(sends, 0);
        authority
            .send_worldport_ack(current, || {
                sends += 1;
                Ok(())
            })
            .unwrap();
        authority
            .send_worldport_ack(current, || {
                sends += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(sends, 1);
        assert!(authority.with_movement_send(|| ()).is_none());
        assert!(shared.state.lock().unwrap().ground_pose.is_none());
    }
    #[test]
    fn epoch_and_pending_retire_old_capabilities() {
        let shared = Arc::new(MovementAuthority {
            state: Mutex::new(Default::default()),
        });
        let old = shared.install(4, 7);
        let token = old.observe_transfer(&port()).unwrap().unwrap();
        let new = shared.install(5, 7);
        let current = new.observe_transfer(&port()).unwrap().unwrap();
        old.send_worldport_ack(token, || panic!("stale handle"))
            .unwrap();
        new.send_worldport_ack(token, || panic!("stale token"))
            .unwrap();
        new.observe_transfer(&Packet::Pending {
            map_id: 2,
            transport: None,
        })
        .unwrap();
        new.send_worldport_ack(current, || panic!("retired token"))
            .unwrap();
    }
}
