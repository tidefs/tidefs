(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Arith.PeanoNat Lia.
From TideMount Require MountLabelActivation.

(* One stop-and-wait lane in one installed session. A tag names the
   authenticated request, including domain, direction and ordinal. The
   peer checks the full binding before consulting the cache. [fresh]
   includes the ordinal, generation and predecessor checks. *)
Record Frame := frame {
  admitted : bool;
  tag : nat;
  op : nat;
  fresh : bool
}.
Inductive Lane := Live (last : nat) (cached : option (nat * nat)) | Fenced.
Inductive Result := Ignore | Repeat (bytes : nat) | Advance | Dispatch | Fail.
Definition step (l : Lane) (f : Frame) (dispatch ok : bool) (reply : nat) :=
  match l with
  | Fenced => (Fenced, Ignore)
  | Live last cached =>
    if admitted f then
      let retry := match cached with
                   | Some (t, _) => Nat.eqb (tag f) t
                   | None => false
                   end in
      if retry then (l, Repeat (snd (match cached with Some c => c | None => (0,0) end)))
      else if fresh f && (last <=? op f) && ok then
        (Live (op f) (Some (tag f, reply)), if dispatch then Dispatch else Advance)
      else (Fenced, Fail)
    else (l, Ignore)
  end.

Theorem no_foreign_effect l f d ok r : admitted f = false ->
  step l f d ok r = (l, Ignore).
Proof. destruct l; simpl; intros E; try rewrite E; reflexivity. Qed.

Theorem identical_retry last f answer dispatch ok other : admitted f = true ->
  let lane := Live last (Some (tag f, answer)) in
  step lane f dispatch ok other = (lane, Repeat answer).
Proof. cbn. intros E. rewrite E, Nat.eqb_refl. reflexivity. Qed.

Theorem dispatch_installs_answer l f ok r next :
  step l f true ok r = (next, Dispatch) ->
  admitted f = true /\ fresh f = true /\ ok = true /\
  next = Live (op f) (Some (tag f, r)).
Proof.
  destruct l as [last cached|]; cbn; try discriminate.
  destruct (admitted f); [|discriminate].
  destruct (match cached with Some (t, _) => tag f =? t | None => false end);
    [discriminate|].
  destruct (fresh f && (last <=? op f) && ok) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. intros H. inversion H; subst. tauto.
Qed.

Theorem dispatch_once l f ok r next : step l f true ok r = (next, Dispatch) ->
  forall later_ok later_reply, step next f true later_ok later_reply = (next, Repeat r).
Proof.
  intros H. apply dispatch_installs_answer in H as (A & _ & _ & ->).
  intros. apply identical_retry. exact A.
Qed.

Theorem no_old_dispatch last saved f ok r next : op f < last ->
  step (Live last saved) f true ok r <> (next, Dispatch).
Proof.
  cbn. intros E. destruct (admitted f); [|discriminate].
  destruct (match saved with Some (t, _) => tag f =? t | None => false end);
    [discriminate|].
  apply Nat.leb_gt in E. rewrite E, andb_false_r. discriminate.
Qed.

Theorem failed_dispatch_terminal l f r next : step l f true false r = (next, Fail) ->
  forall g d ok reply, step next g d ok reply = (Fenced, Ignore).
Proof.
  destruct l as [last cached|]; cbn; try discriminate.
  destruct (admitted f); [|discriminate].
  destruct (match cached with Some (t, _) => tag f =? t | None => false end);
    [discriminate|].
  rewrite andb_false_r. intros H. inversion H; subst. reflexivity.
Qed.

(* The file grant stays pinned while the mounted owner advances. A clean
   handback conveys the owner's final Pool generation, not the wire pin.
   Assume one history for the selected Pool and mounted dataset. *)
Definition file_handback (pin closed : nat) (clean exported : bool) :=
  if clean && exported && (pin <=? closed) then Some closed else None.
Definition file_grant (floor probe mounted : nat) (same_dataset : bool) :=
  if same_dataset && (floor <=? probe) && (probe <=? mounted)
  then Some mounted else None.

Theorem file_successor_floor pin closed clean exported floor probe mounted same next :
  file_handback pin closed clean exported = Some floor ->
  file_grant floor probe mounted same = Some next ->
  clean = true /\ exported = true /\ same = true /\
  pin <= closed /\ floor = closed /\ closed <= probe /\ probe <= next /\ next = mounted.
Proof.
  unfold file_handback, file_grant.
  destruct (clean && exported && (pin <=? closed)) eqn:H; [|discriminate].
  destruct (same && (floor <=? probe) && (probe <=? mounted)) eqn:G; [|discriminate].
  repeat rewrite andb_true_iff in H, G.
  repeat rewrite Nat.leb_le in H. repeat rewrite Nat.leb_le in G.
  intros [= E] [= F]. subst floor next. repeat split; intuition.
Qed.

Theorem old_file_copy_refused pin closed floor candidate mounted :
  file_handback pin closed true true = Some floor -> candidate < closed ->
  file_grant floor candidate mounted true = None.
Proof.
  unfold file_handback. cbn. destruct (pin <=? closed); [|discriminate].
  intros E L. inversion E; subst. apply Nat.leb_gt in L.
  unfold file_grant. now rewrite L.
Qed.

(* Only the private, per-child return channel can give the supervisor a
   closing generation. None includes a short record or disconnect. *)
Definition replace_owner (session opened : nat) (drained exited : bool)
    (record : option nat) :=
  match record with
  | Some closed => if drained && exited && (opened <=? closed)
                   then Some (S session, closed) else None
  | None => None
  end.

Theorem successor_requires_return session opened drained exited record next floor :
  replace_owner session opened drained exited record = Some (next, floor) ->
  drained = true /\ exited = true /\ record = Some floor /\
  opened <= floor /\ next = S session.
Proof.
  destruct record as [closed|]; [|discriminate]. unfold replace_owner.
  destruct (drained && exited && (opened <=? closed)) eqn:H; [|discriminate].
  repeat rewrite andb_true_iff in H. rewrite Nat.leb_le in H.
  intros [= E F]. subst floor next. intuition.
Qed.

(* One record per attachment. A process restart observes only the
   last durable record. Assume exclusive access and no storage rollback.
   No grant bytes leave until [Busy] has reached stable storage. *)
Module Handoff.
Inductive RecordState := Clean (last floor : nat) | Busy (session opened : nat).
Definition issue (record : RecordState) (same synced : bool) (limit probe opened : nat) :=
  match record with
  | Clean last floor =>
      if same && synced && (last <? limit) && (floor <=? probe) && (probe <=? opened)
      then Some (Busy (S last) opened) else None
  | Busy _ _ => None
  end.
Definition finish (session opened : nat) (drained exited : bool) (record : option nat) :=
  match replace_owner session opened drained exited record with
  | Some (_, closed) => Clean session closed
  | None => Busy session opened
  end.

(* A reset may drain DMA after a storage exchange went ambiguous. That
   drain cannot stand in for a clean storage receipt. *)
Definition serial_block_finish session opened fenced drained exited record :=
  finish session opened (negb fenced && drained) exited record.

Theorem fenced_retirement_stays_busy session opened drained exited record :
  serial_block_finish session opened true drained exited record = Busy session opened.
Proof. destruct record; reflexivity. Qed.

Theorem grant_is_durable last floor same synced limit probe opened issued :
  issue (Clean last floor) same synced limit probe opened = Some issued ->
  same = true /\ synced = true /\ S last <= limit /\ floor <= probe /\ probe <= opened /\
  issued = Busy (S last) opened.
Proof.
  unfold issue. destruct (same && synced && (last <? limit) && (floor <=? probe) &&
    (probe <=? opened)) eqn:H; [|discriminate].
  repeat rewrite andb_true_iff in H. rewrite Nat.ltb_lt in H.
  repeat rewrite Nat.leb_le in H. intros [= E]. subst issued. intuition.
Qed.

Theorem unfinished_refuses session opened same synced limit probe next :
  issue (Busy session opened) same synced limit probe next = None.
Proof. reflexivity. Qed.

Theorem restarted_grant session opened drained exited record same synced limit probe next issued :
  issue (finish session opened drained exited record) same synced limit probe next = Some issued ->
  exists closed, drained = true /\ exited = true /\ record = Some closed /\
    opened <= closed /\ closed <= probe /\ probe <= next /\
    issued = Busy (S session) next.
Proof.
  unfold finish. destruct (replace_owner session opened drained exited record)
    as [[number closed]|] eqn:R; [|discriminate].
  apply successor_requires_return in R. intros G. apply grant_is_durable in G.
  exists closed. intuition.
Qed.
(* Explicit recovery advances directly to busy: the old owner did not
   return cleanly. The confirmed token names the root selected under the
   new owner's exclusive probe, not any other root at the same floor. *)
Definition recover record retired fenced same synced limit floor selected digest
    approved_generation approved_digest opened :=
  match record with
  | Busy last lower =>
      if fenced && (last =? retired) && (selected =? approved_generation) &&
         (digest =? approved_digest)
      then issue (Clean last (Nat.max lower floor)) same synced limit selected opened
      else None
  | Clean _ _ => None
  end.

Theorem recovered_grant last lower retired fenced same synced limit floor selected digest
    approved_generation approved_digest opened issued :
  recover (Busy last lower) retired fenced same synced limit floor selected digest
    approved_generation approved_digest opened = Some issued ->
  fenced = true /\ retired = last /\ selected = approved_generation /\
  digest = approved_digest /\ lower <= selected /\ floor <= selected /\
  selected <= opened /\ same = true /\ synced = true /\ issued = Busy (S last) opened.
Proof.
  cbn. destruct (fenced && (last =? retired) && (selected =? approved_generation) &&
    (digest =? approved_digest)) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. repeat rewrite Nat.eqb_eq in E.
  intros H. apply grant_is_durable in H.
  destruct H as (I & S & L & F & G & B).
  apply Nat.max_lub_iff in F. intuition.
Qed.

End Handoff.

(* The card names a dataset, not a FUSE opcode allowlist. The ordinary
   mount resolves the effective catalog property, including inheritance.
   [opened] includes successful policy resolution and runtime admission. *)
Module FileAccess.
Import MountLabelActivation.

Definition select_access requested catalog :=
  if requested || catalog then ReadOnly else Writable.

Theorem restricted_file_grant requested catalog exact opened :
  requested = true \/ catalog = true ->
  let access := select_access requested catalog in
  serve_carrier access exact opened <> Some ReopenWritable /\
  writes_on_export (after_probe (claim requested) access exact) = false.
Proof.
  intros H. assert (select_access requested catalog = ReadOnly) as E.
  { unfold select_access. now rewrite (proj2 (orb_true_iff _ _) H). }
  rewrite E. split.
  - apply (proj1 (no_writable_effects_for_readonly_carrier exact opened)).
  - apply resolved_readonly_cannot_touch_labels.
Qed.
End FileAccess.

(* The authenticated attachment survives the guest unmount. An exact
   transport replay returns the old answer without entering this transition.
   Freshness uses the transport operation ID, not the new kernel FUSE ID. *)
Module FileRemount.
Inductive Phase := Unused | Mounted | Destroyed | Fenced.
Inductive Request := Init | Other.

Definition receive phase remount drained ordinary request fresh admitted :=
  match phase with
  | Unused => if fresh && admitted then Mounted else phase
  | Destroyed =>
      match request with
      | Init =>
          if remount && drained && ordinary && fresh && admitted
          then Mounted else Fenced
      | Other => Fenced
      end
  | _ => phase
  end.

Definition can_return phase drained :=
  match phase with Unused | Destroyed => drained | _ => false end.

(* Accept before staging any body fragment. Even an uncompleted INIT or
   no-reply request ends the unused exception. Failed exchanges fence. *)
Theorem first_accepted_fragment_requires_destroy remount drained ordinary request :
  can_return (receive Unused remount drained ordinary request true true) drained = false.
Proof. reflexivity. Qed.

Theorem file_return_requires_platform_drain phase drained fenced :
  fenced && can_return phase drained = true ->
  fenced = true /\ drained = true /\ (phase = Unused \/ phase = Destroyed).
Proof. destruct phase, drained, fenced; cbn; intuition discriminate. Qed.

Theorem remount_requires_drained_fresh_init remount drained ordinary request fresh admitted :
  receive Destroyed remount drained ordinary request fresh admitted = Mounted ->
  request = Init /\ remount = true /\ drained = true /\ ordinary = true /\
  fresh = true /\ admitted = true.
Proof.
  destruct request; cbn; [|discriminate].
  destruct (remount && drained && ordinary && fresh && admitted) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. intuition.
Qed.

Theorem previous_destroy_cannot_return_remounted_attachment remount drained ordinary fresh admitted :
  can_return (receive Destroyed remount drained ordinary Init fresh admitted) drained = false.
Proof. cbn. now destruct (remount && drained && ordinary && fresh && admitted). Qed.
End FileRemount.

Module SnapshotAccess.
(* Neither an absent path nor a live object at the selected path constitutes
   snapshot custody. The mounted/volume view supplies the selected identity. *)
Definition admit (snapshot : option nat) (wanted : nat) (read_only : bool) :=
  match snapshot with
  | Some actual => read_only && (wanted =? actual)
  | None => false
  end.
Theorem snapshot_grant snapshot wanted read_only :
  admit snapshot wanted read_only = true ->
  snapshot = Some wanted /\ read_only = true.
Proof.
  destruct snapshot as [actual|]; cbn; [|discriminate].
  rewrite andb_true_iff, Nat.eqb_eq. intros [-> ->]. auto.
Qed.
End SnapshotAccess.

Module HostPorts.
(* The trusted supervisor supplies the configured names. The kernel reports
   the name and mode of each inherited descriptor, or no usable TAP. *)
Definition matches_tap expected (observed : option (nat * bool)) :=
  match observed with
  | Some (name, plain) => (name =? expected) && plain
  | None => false
  end.
Definition start_owners block file block_fd file_fd :=
  negb (block =? file) && matches_tap block block_fd && matches_tap file file_fd.

Theorem tap_owners_require_exact_pair block file block_fd file_fd :
  start_owners block file block_fd file_fd = true ->
  block <> file /\ block_fd = Some (block, true) /\ file_fd = Some (file, true).
Proof.
  unfold start_owners.
  rewrite !Bool.andb_true_iff, Bool.negb_true_iff, Nat.eqb_neq.
  intros [[different hb] hf].
  split; [exact different|].
  unfold matches_tap in hb, hf.
  destruct block_fd as [[b pb]|], file_fd as [[f pf]|]; try discriminate.
  apply Bool.andb_true_iff in hb, hf.
  destruct hb as [hb ->], hf as [hf ->].
  apply Nat.eqb_eq in hb, hf. now subst.
Qed.
End HostPorts.

Module HostPacket.
(* Kernel observations on the inherited descriptor. A trusted supervisor
   supplies the expected interface and MAC and keeps the binding stable. *)
Record Binding := binding {
  interface : option nat;
  source_mac : nat;
  whole_frame : bool;
  tide_protocol : bool;
  ingress_only : bool
}.
Definition matches expected mac (fd : Binding) :=
  match interface fd with
  | Some name => (name =? expected) && (source_mac fd =? mac) &&
                 whole_frame fd && tide_protocol fd && ingress_only fd
  | None => false
  end.

Theorem packet_requires_exact_binding expected mac fd :
  matches expected mac fd = true ->
  interface fd = Some expected /\ source_mac fd = mac /\
  whole_frame fd = true /\ tide_protocol fd = true /\ ingress_only fd = true.
Proof.
  unfold matches. destruct (interface fd) as [name|]; [|discriminate].
  rewrite !Bool.andb_true_iff, !Nat.eqb_eq. intuition congruence.
Qed.
End HostPacket.

Module PacketBootstrap.
(* The launcher may only cross into deployment after both interface
   opens, removal of its capabilities and prevention of privilege gain. *)
Definition launch first second unprivileged dropped sealed :=
  first && second && unprivileged && dropped && sealed.

Theorem launch_after_capability_drop first second unprivileged dropped sealed :
  launch first second unprivileged dropped sealed = true ->
  first = true /\ second = true /\ unprivileged = true /\ dropped = true /\ sealed = true.
Proof. unfold launch. rewrite !Bool.andb_true_iff. intuition. Qed.
End PacketBootstrap.

Module PairedPool.
(* One existing import claim covers both independently checked exports.
   A return is certification of the export, not just of one DMA drain. *)
Definition issue claimed block_authorized file_authorized block_saved file_saved :=
  claimed && block_authorized && file_authorized && block_saved && file_saved.

Definition handback block_drained file_drained exported exited :=
  block_drained && file_drained && exported && exited.

Theorem paired_grants_require_both claimed block_authorized file_authorized block_saved file_saved :
  issue claimed block_authorized file_authorized block_saved file_saved = true ->
  claimed = true /\ block_authorized = true /\ file_authorized = true /\
    block_saved = true /\ file_saved = true.
Proof. unfold issue. rewrite !Bool.andb_true_iff. intuition. Qed.

Theorem paired_return_requires_both block_drained file_drained exported exited :
  handback block_drained file_drained exported exited = true ->
  block_drained = true /\ file_drained = true /\ exported = true /\ exited = true.
Proof. unfold handback. rewrite !Bool.andb_true_iff. intuition. Qed.

(* A crash between history writes may leave one record clean. An ordinary
   restart requires both clean. Recovery requires at least one busy record,
   both exact recorded sessions, and confirmed approval of one root. *)
Definition recover fenced block_busy file_busy block_exact file_exact root_exact :=
  fenced && (block_busy || file_busy) && block_exact && file_exact && root_exact.

Theorem paired_recovery_requires_exact_approval fenced block_busy file_busy block_exact file_exact root_exact :
  recover fenced block_busy file_busy block_exact file_exact root_exact = true ->
  fenced = true /\ (block_busy = true \/ file_busy = true) /\
    block_exact = true /\ file_exact = true /\ root_exact = true.
Proof. unfold recover. rewrite !Bool.andb_true_iff, Bool.orb_true_iff. intuition. Qed.

(* Pool writability is necessary but not sufficient for a guest edit.
   A read-only pin also keeps the wire generation fixed across publications
   by the sibling. *)
Definition block_edit pool_writable readonly := pool_writable && negb readonly.
Definition block_generation (readonly : bool) (before after : nat) :=
  if readonly then before else after.

Theorem paired_readonly_block_unchanged pool_writable old canonical :
  block_edit pool_writable true = false /\ block_generation true old canonical = old.
Proof. destruct pool_writable; cbn; auto. Qed.

(* Separate the Pool-wide reopen fence from the selected filesystem's
   recovery policy. Startup replay and orphan cleanup both need file
   authority; the volume publisher does not. *)
Definition file_edit unfenced pool_writable file_readonly :=
  unfenced && pool_writable && negb file_readonly.
Definition volume_edit unfenced pool_writable volume_readonly :=
  unfenced && block_edit pool_writable volume_readonly.

Theorem paired_file_readonly_does_not_grant_replay_or_block_volume unfenced :
  file_edit unfenced true true = false /\ volume_edit unfenced true false = unfenced.
Proof. destruct unfenced; cbn; auto. Qed.

Theorem paired_fence_stops_both pool_writable file_readonly volume_readonly :
  file_edit false pool_writable file_readonly = false /\
  volume_edit false pool_writable volume_readonly = false.
Proof. split; reflexivity. Qed.
End PairedPool.

(* The Wishbone slave checks the sequence and the link checks the session.
   Here a commit may have taken effect even when the bus master has no
   confirmation. Neither a missing generation word nor a later failed
   status read grants permission to enable a link. *)
Module Board.
Record Receipt := receipt {
  programmed : bool; (* admitted record and ACKs through install *)
  requested : nat;
  observed : option nat; (* both words, while offline *)
  ready : bool (* status read: locked, bound, offline, safe *)
}.
Definition confirmed r :=
  match observed r with
  | Some n => programmed r && (requested r =? n) && ready r
  | None => false
  end.
Definition checked r :=
  programmed r = true /\ observed r = Some (requested r) /\ ready r = true.
Lemma confirmation r : confirmed r = true <-> checked r.
Proof.
  destruct r as [ack want [seen|] status]; unfold confirmed, checked; cbn.
  - rewrite !andb_true_iff, Nat.eqb_eq. intuition congruence.
  - intuition discriminate.
Qed.

(* Pair of link enables, not the two hardware bound bits. *)
Definition boot block file :=
  if confirmed block && confirmed file then (true,true) else (false,false).
Definition rebind (files other : bool) r :=
  if files then (other,confirmed r) else (confirmed r,other).
Theorem cold_release block file :
  boot block file = (false,false) \/
  (boot block file = (true,true) /\ checked block /\ checked file).
Proof.
  unfold boot. destruct (confirmed block && confirmed file) eqn:E; [right|now left].
  rewrite andb_true_iff, !confirmation in E. auto.
Qed.
(* Warm replacement keeps the sealed map. The two link permissions
   change only after both installations and both durable successor records. *)
Definition replace_pair retired_b retired_f returned recorded_b recorded_f block file :=
  if retired_b && retired_f && returned && recorded_b && recorded_f
  then boot block file else (false,false).

Theorem paired_replacement_requires_both rb rf returned hb hf block file :
  replace_pair rb rf returned hb hf block file = (true,true) ->
  rb = true /\ rf = true /\ returned = true /\ hb = true /\ hf = true /\
    checked block /\ checked file.
Proof.
  unfold replace_pair.
  destruct (rb && rf && returned && hb && hf) eqn:E; [|discriminate].
  rewrite !andb_true_iff in E.
  destruct (cold_release block file); intuition congruence.
Qed.

(* Even a completed hardware install cannot release platform exclusion
   if the supervisor did not receive the full serial acknowledgment. *)
Definition reprobe (serial_receipt : bool) (enabled : bool * bool) :=
  if serial_receipt then enabled else (false,false).

Theorem lost_pair_reply_keeps_exclusion enabled : reprobe false enabled = (false,false).
Proof. reflexivity. Qed.
Theorem isolated_release files other r :
  let ports := rebind files other r in
  (if files then fst ports else snd ports) = other /\
  ((if files then snd ports else fst ports) = true <-> checked r).
Proof. destruct files; split; [reflexivity|apply confirmation|reflexivity|apply confirmation]. Qed.
End Board.
