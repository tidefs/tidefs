(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* Fixed roster indexed by slot. Leaf, domain (pool/dataset/root/config) and
   RPC families are abstract identities with decidable equality. The peer
   certificate comes from TLS, not from the untrusted envelope. *)
Record call := Call { peer:nat; incarnation:nat; domain:nat; family:nat; term:nat; round:nat }.
Definition accept (pins:list nat) (actual:nat) (r c:call) :=
 nth_error pins (peer c) = Some actual /\ peer r = peer c /\ incarnation r = incarnation c /\
 domain r = domain c /\ family r = S (family c) /\ term r = term c /\ round r = round c.
Theorem reply_unique_context pins leaf r c d : accept pins leaf r c -> accept pins leaf r d -> c=d.
Proof. unfold accept. destruct c,d; simpl. intuition congruence. Qed.
Theorem distinct_targets_require_distinct_tls_peers (pins:list nat) l k r s c d :
 NoDup pins -> accept pins l r c -> accept pins k s d -> peer c <> peer d -> l <> k.
Proof. intros N [A _] [B _] P E. subst k. apply P. apply (proj1 (NoDup_nth_error pins) N).
 - apply nth_error_Some; rewrite A; discriminate.
 - now rewrite A, B.
Qed.
(* The digest is modeled as exact equality of the ordered voter identities.
   A route is only a way to reach a pin: rebuilding a transport after restart
   may change addresses without creating a different membership. *)
Record voter_identity := VoterIdentity { leaf_pin:nat; member_incarnation:nat }.
Definition roster := list voter_identity.
Definition reopen_roster (persisted configured:roster) := persisted = configured.
Definition dispatch_from (persisted presented:roster) (slot leaf generation:nat) :=
  persisted = presented /\
  nth_error persisted slot = Some (VoterIdentity leaf generation).

Theorem changed_roster_cannot_reopen persisted configured :
  persisted <> configured -> ~ reopen_roster persisted configured.
Proof. unfold reopen_roster. auto. Qed.

Theorem shared_pin_cannot_cross_rosters persisted presented slot leaf generation :
  persisted <> presented ->
  ~ dispatch_from persisted presented slot leaf generation.
Proof. unfold dispatch_from. intuition. Qed.

Theorem dispatched_peer_is_exact_durable_identity persisted configured remote slot leaf generation :
  reopen_roster persisted configured -> dispatch_from configured remote slot leaf generation ->
  dispatch_from persisted remote slot leaf generation.
Proof. unfold reopen_roster. intros -> H. exact H. Qed.

(* Optional partial match is qualified against the actual (term,index) IDs of
   this append, never merely a reported numeric index. *)
Definition logid := (nat*nat)%type.
Definition partial (prev:option logid) (batch:list logid) (ack:option logid) :=
 ack=prev \/ exists id, ack=Some id /\ In id batch.
Theorem partial_cannot_advance_past_batch prev batch a limit :
 (forall id, prev=Some id -> snd id<=limit) ->
 (forall id, In id batch -> snd id<=limit) ->
 partial prev batch (Some a) -> snd a<=limit.
Proof. intros P B [H|(i & E & I)].
 - exact (P a (eq_sym H)).
 - injection E as E; subst i. exact (B a I). Qed.

(* Two separate streams may return to one lane. Keep both only when each
   exchange finished; having a stream never supplies a reply for its next call. *)
Definition recycle (complete:bool) (stream:nat) (idle:list nat) :=
 if complete && (length idle <? 2) then stream :: idle else idle.

Theorem two_completed_streams_remain_reusable a b :
 recycle true b (recycle true a []) = [b;a].
Proof. reflexivity. Qed.

Theorem incomplete_stream_does_not_enter_idle stream idle :
 ~In stream idle -> ~In stream (recycle false stream idle).
Proof. auto. Qed.

Theorem cached_stream_does_not_accept_old_reply pins leaf r c d :
 accept pins leaf r c -> round c <> round d -> ~accept pins leaf r d.
Proof. intros A N B. apply N. now rewrite (reply_unique_context pins leaf r c d A B). Qed.

(* A block voter authenticates both endpoints at the handshake and samples
   its own clock again at dispatch or reply acceptance. Idle retention has no
   effect on the earlier of the two negotiated leaf expiration times. *)
Definition live_block_exchange now local remote := now <= Nat.min local remote.

Theorem expired_endpoint_stops_block_exchange now local remote :
 local < now \/ remote < now -> ~ live_block_exchange now local remote.
Proof. unfold live_block_exchange. intros [H|H] B.
 - exact ((proj2 (Nat.nle_gt _ _) H) (Nat.le_trans _ _ _ B (Nat.le_min_l _ _))).
 - exact ((proj2 (Nat.nle_gt _ _) H) (Nat.le_trans _ _ _ B (Nat.le_min_r _ _))).
Qed.

Theorem block_exchange_ends_at_first_leaf local remote :
 live_block_exchange (Nat.min local remote) local remote.
Proof. apply Nat.le_refl. Qed.

(* A foreground process has one lifetime for both listeners. A watchdog
   tick after service expiry can stop that process but is not a membership
   decision or a receipt for any grant. *)
Definition service_expiry_tick (now expiry:nat) (running:bool) :=
 running && (now <=? expiry).
Definition supervise_service now expiry (state:bool * (roster * list nat)) :=
 (service_expiry_tick now expiry (fst state), snd state).

Theorem service_expiry_stops_both_listeners now expiry running members grants :
 expiry < now -> supervise_service now expiry (running, (members, grants)) =
                 (false, (members, grants)).
Proof.
 intros H. unfold supervise_service, service_expiry_tick; simpl.
 rewrite (proj2 (Nat.leb_gt now expiry) H), andb_false_r. reflexivity.
Qed.

Theorem stopped_service_does_not_restart_on_clock_change now expiry members grants :
 supervise_service now expiry (false, (members, grants)) = (false, (members, grants)).
Proof. reflexivity. Qed.
