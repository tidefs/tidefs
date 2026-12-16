(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat Lia List.
Require FilesystemApply FilesystemRead RecallWorker ReleaseReceipt QuorumCut QueueRecall.

(* A transport failure may conceal a committed rename. No subsequent
   namespace operation may start while the exact pending request is unresolved. *)
Inductive state := Idle | Pending | Closed.
Definition may_observe s := match s with Idle => true | _ => false end.
Definition may_start s := may_observe s.
Definition resolve s exact quorum :=
  match s with Pending => if exact && quorum then Idle else Pending | other => other end.
Definition may_return s unmounted := match s with Idle => unmounted | _ => false end.

(* Capacity is not derivable from a grant or an inode observation. The
   clustered carrier has no verified capacity result to publish. *)
Inductive capacity_reply := CapacityUnsupported | CapacityUnavailable
                         | CapacityReported (total free : nat).
Definition observe_capacity s (fresh : bool) (verified : option (nat * nat)) :=
  match verified with
  | None => CapacityUnsupported
  | Some (total, free) =>
      if may_observe s && fresh then CapacityReported total free else CapacityUnavailable
  end.

Theorem no_capacity_without_verified_result s fresh :
  observe_capacity s fresh None = CapacityUnsupported.
Proof. reflexivity. Qed.

Theorem reported_capacity_requires_verified_result s fresh verified total free :
  observe_capacity s fresh verified = CapacityReported total free ->
  s = Idle /\ fresh = true /\ verified = Some (total, free).
Proof.
  destruct verified as [[t f]|], s, fresh; simpl; try discriminate.
  intros E. inversion E; auto.
Qed.
Theorem pending_blocks_observation_and_return unmounted :
  may_observe Pending = false /\ may_start Pending = false /\ may_return Pending unmounted = false.
Proof. repeat split. Qed.
Theorem unused_unmounted_queue_may_return : may_return Idle true = true.
Proof. reflexivity. Qed.

(* A stop request wins before receiving more work. It does not complete
   teardown or resolve an already submitted edit. *)
Definition receive_after_stop (stop_ready request_ready : bool) :=
  negb stop_ready && request_ready.

Theorem stop_preempts_new_request request_ready :
  receive_after_stop true request_ready = false.
Proof. reflexivity. Qed.

Inductive native_receive_action := PollAgain | StopLoop | DispatchRequest.

Definition native_receive_step (stop_ready request_read : bool) :=
  if stop_ready then StopLoop else if request_read then DispatchRequest else PollAgain.

Theorem canceled_native_receive_polls_for_stop :
  native_receive_step false false = PollAgain /\
  forall request_read, native_receive_step true request_read = StopLoop.
Proof. split; reflexivity. Qed.

(* Returning EINTR to a native range read neither publishes its bytes
   nor resolves an edit that was already pending. *)
Definition finish_native_range (stop_ready verified : bool) (s : state) :=
  (s, negb stop_ready && verified && may_observe s).

Theorem stopped_range_publishes_no_bytes_and_preserves_return_gate s verified destroyed :
  snd (finish_native_range true verified s) = false /\
  may_return (fst (finish_native_range true verified s)) destroyed = may_return s destroyed.
Proof. split; reflexivity. Qed.

(* A pipe diagnostic is one nonblocking attempt. After it returns, the
   stopped loop enters teardown regardless of whether the line was sent.
   Teardown must still complete before the holder can return the grant. *)
Definition return_after_stop_diagnostic s destroyed (output : QueueRecall.progress_result) :=
  match output with
  | QueueRecall.Printed | QueueRecall.OutputError => may_return s destroyed
  end.

Theorem full_pipe_preserves_stopped_mount_return s destroyed staged :
  return_after_stop_diagnostic s destroyed (QueueRecall.pipe_progress staged false) =
  may_return s destroyed.
Proof. destruct staged; reflexivity. Qed.

(* Local preflight selects a request, not writer authority. A later
   device failure still refuses attachment even after a grant arrived. *)
Inductive mount_request := NoWriterRequest | AcquireWriter | QueueWriter.
Definition mount_preflight (fuse_device queued : bool) :=
  if fuse_device then if queued then QueueWriter else AcquireWriter else NoWriterRequest.
Definition mount_device_admits fuse_device now grant_confirmed :=
  fuse_device && now && grant_confirmed.

Theorem unusable_fuse_device_sends_no_writer_request queued :
  mount_preflight false queued = NoWriterRequest.
Proof. reflexivity. Qed.

Theorem fuse_open_failure_sends_no_writer_request path_matches fd_matches queued :
  mount_preflight (path_matches && false && fd_matches) queued = NoWriterRequest.
Proof. destruct path_matches; reflexivity. Qed.

Definition native_mount_preflight fuse_device target_verified queued :=
  mount_preflight (fuse_device && target_verified) queued.

Theorem unverified_mount_target_sends_no_writer_request fuse_device queued :
  native_mount_preflight fuse_device false queued = NoWriterRequest.
Proof. destruct fuse_device; reflexivity. Qed.

(* Linux registers FUSE with a fixed misc device number. Checking only
   character-device type would admit, for example, the null device. *)
Definition linux_fuse_device (character : bool) (major minor : nat) :=
  character && Nat.eqb major 10 && Nat.eqb minor 229.

Theorem foreign_fuse_device_sends_no_writer_request character major minor queued :
  (major, minor) <> (10, 229) ->
  mount_preflight (linux_fuse_device character major minor) queued = NoWriterRequest.
Proof.
  intro foreign. unfold linux_fuse_device.
  destruct character, (Nat.eqb major 10) eqn:M, (Nat.eqb minor 229) eqn:N;
    try reflexivity.
  apply Nat.eqb_eq in M, N. subst major minor. contradiction.
Qed.

Theorem mounted_device_requires_second_check fuse_device now grant_confirmed :
  mount_device_admits fuse_device now grant_confirmed = true ->
  now = true /\ grant_confirmed = true.
Proof. destruct fuse_device, now, grant_confirmed; simpl; intuition discriminate. Qed.

(* A selected grant still needs the original mountpoint. Refusing the
   replacement leaves the unused, idle queue eligible for exact return. *)
Definition mountpoint_admits selected matches_original :=
  selected && matches_original.

Theorem replaced_mountpoint_refuses_attachment_and_permits_idle_return selected :
  mountpoint_admits selected false = false /\ may_return Idle true = true.
Proof. destruct selected; split; reflexivity. Qed.

(* The directory observation used for native attachment comes after the
   verified-view wait. An earlier match does not authorize attachment. *)
Definition native_mount_admits view_ready same_directory_after_wait same_mount_after_wait
                               empty_after_wait signal_pending :=
  mountpoint_admits view_ready same_directory_after_wait && same_mount_after_wait &&
  empty_after_wait && negb signal_pending.

Theorem native_mount_needs_empty_post_view_directory_and_clear_stop ready same mount empty stopped :
  native_mount_admits ready same mount empty stopped = true ->
  ready = true /\ same = true /\ mount = true /\ empty = true /\ stopped = false.
Proof. destruct ready, same, mount, empty, stopped; simpl; intuition discriminate. Qed.

(* A matching inode alone does not admit a bind cover or an unverified
   mount identity. This models the observation, not the later syscall. *)
Theorem bind_cover_refuses_attachment_and_permits_idle_return ready empty stopped :
  native_mount_admits ready true false empty stopped = false /\
  may_return Idle true = true.
Proof. destruct ready; split; reflexivity. Qed.

(* This is one metadata observation, not a pin for the later mount syscall.
   A missing observation or a special file cannot supply a root mode. *)
Inductive mount_target_kind := TargetDirectory | TargetRegular | TargetSpecial.

Definition pure_linux_root_mode (target : option (mount_target_kind * nat)) :=
  match target with
  | Some (TargetDirectory, mode) | Some (TargetRegular, mode) => Some mode
  | _ => None
  end.

Theorem pure_linux_mount_uses_only_supported_target_metadata mode :
  pure_linux_root_mode (Some (TargetDirectory, mode)) = Some mode /\
  pure_linux_root_mode (Some (TargetRegular, mode)) = Some mode /\
  pure_linux_root_mode (Some (TargetSpecial, mode)) = None /\
  pure_linux_root_mode None = None /\ may_return Idle true = true.
Proof. repeat split. Qed.

(* Duplication keeps the same open device and sets close-on-exec in one
   step. This models the carrier's copy, not the library's original. *)
Definition libfuse3_copy_channel (device : nat) (duplicated : bool) : option (nat * bool) :=
  if duplicated then Some (device, true) else None.

Definition channel_after_exec (channel : option (nat * bool)) : option nat :=
  match channel with Some (device, false) => Some device | _ => None end.

Theorem libfuse3_channel_copy_preserves_device_and_closes_on_exec device duplicated :
  libfuse3_copy_channel device duplicated =
    (if duplicated then Some (device, true) else None) /\
  channel_after_exec (libfuse3_copy_channel device duplicated) = None.
Proof. destruct duplicated; split; reflexivity. Qed.

(* The receive flag sets the descriptor bit when Linux installs the
   helper's descriptor, before any userspace handling or exec. *)
Definition receive_fusermount_channel (incoming : option nat) (cloexec : bool) :=
  option_map (fun device => (device, cloexec)) incoming.

Theorem fusermount_receive_sets_close_on_exec_at_install incoming :
  option_map fst (receive_fusermount_channel incoming true) = incoming /\
  channel_after_exec (receive_fusermount_channel incoming true) = None /\
  channel_after_exec (receive_fusermount_channel incoming false) = incoming.
Proof. destruct incoming; repeat split. Qed.

(* Stopping the holder closes its connection, not a pathname. Model a
   namespace that can change independently and never give session stop
   a transition on it. Kernel disconnection on last close is a premise. *)
Definition stop_fuse_channel (namespace : nat -> option nat) (s : state) :=
  (namespace, false, may_return s true).

Theorem native_channel_stop_preserves_namespace namespace s :
  fst (fst (stop_fuse_channel namespace s)) = namespace.
Proof. reflexivity. Qed.

Theorem native_channel_stop_preserves_return_gate namespace s :
  snd (fst (stop_fuse_channel namespace s)) = false /\
  snd (stop_fuse_channel namespace s) = may_return s true.
Proof. split; reflexivity. Qed.

Theorem pending_channel_stop_cannot_return namespace :
  snd (stop_fuse_channel namespace Pending) = false.
Proof. reflexivity. Qed.

(* The carrier is already closed before trying the saved edit. The record
   abstracts the exact request (including grant, sequence and operands).
   The RPC layer is responsible for authenticating its terminal decision. *)
Definition stop_retry (channel_open : bool) (pending : option nat) :=
  if channel_open then None else pending.

Definition may_return_after_stop (channel_open : bool) (pending : option nat)
                                 (decision : option nat) quorum :=
  negb channel_open &&
  match pending, decision with
  | None, _ => true
  | Some saved, Some resolved => (saved =? resolved) && quorum
  | Some _, None => false
  end.

Theorem stop_retries_only_the_saved_request channel pending request :
  stop_retry channel pending = Some request -> channel = false /\ pending = Some request.
Proof. destruct channel; simpl; [discriminate | auto]. Qed.

Theorem stop_returns_pending_only_after_exact_quorum saved channel decision quorum :
  may_return_after_stop channel (Some saved) decision quorum = true ->
  channel = false /\ decision = Some saved /\ quorum = true.
Proof.
  destruct channel; [discriminate |].
  destruct decision as [resolved|]; [|discriminate].
  change ((saved =? resolved) && quorum = true ->
          false = false /\ Some resolved = Some saved /\ quorum = true).
  rewrite andb_true_iff, Nat.eqb_eq. intros [-> ->]. auto.
Qed.

Theorem closed_fuse_pending_decision_allows_return saved :
  may_return_after_stop false (Some saved) (Some saved) true = true.
Proof. change ((saved =? saved) && true = true). now rewrite Nat.eqb_refl. Qed.

Theorem idle_closed_fuse_does_not_retry_and_may_return :
  stop_retry false None = None /\ may_return_after_stop false None None false = true.
Proof. split; reflexivity. Qed.

(* The helper receives the original Unix pathname bytes. This preserves
   the lookup key, but does not constrain changes to the mount table. *)
Definition fusermount_unmount_arg (path : list nat) := path.

Theorem fusermount_unmount_uses_original_path (resolve : list nat -> option nat) path :
  resolve (fusermount_unmount_arg path) = resolve path.
Proof. reflexivity. Qed.

(* Helper failure is a diagnostic, not a change to the grant return gate. *)
Definition fusermount_stop_outcome helper_succeeded state destroyed :=
  (negb helper_succeeded, may_return state destroyed).

Theorem fusermount_failure_reports_without_changing_return state destroyed :
  fusermount_stop_outcome false state destroyed = (true, may_return state destroyed).
Proof. reflexivity. Qed.

(* Direct refusal attempts a best-effort diagnostic. A full pipe can
   suppress the line, but it does not change the grant return gate. *)
Definition direct_unmount_refusal (pipe_can_accept : bool) state destroyed :=
  (pipe_can_accept, may_return state destroyed).

Theorem direct_unmount_refusal_diagnostic_preserves_return state destroyed :
  direct_unmount_refusal true state destroyed = (true, may_return state destroyed) /\
  direct_unmount_refusal false state destroyed = (false, may_return state destroyed).
Proof. split; reflexivity. Qed.

(* Linux can decline traversal of a final symlink in the same syscall.
   This models only direct unmount, not parent components or helper fallback. *)
Definition direct_unmount_target (nofollow final_symlink : bool) (resolved : option nat) :=
  if nofollow && final_symlink then None else resolved.

Theorem direct_unmount_nofollow_preserves_symlink_target resolved state destroyed :
  (direct_unmount_target true true resolved, may_return state destroyed) =
  (None, may_return state destroyed) /\
  direct_unmount_target true false resolved = resolved.
Proof. split; reflexivity. Qed.

(* The parent keeps close-on-exec set. Only the helper's pre-exec step
   clears the bit in that child's descriptor table. *)
Definition fusermount_socket_for_child (socket : nat) (helper prepared : bool) :=
  channel_after_exec (Some (socket, negb (helper && prepared))).

Theorem fusermount_socket_exec_is_scoped socket prepared :
  fusermount_socket_for_child socket false prepared = None /\
  fusermount_socket_for_child socket true true = Some socket /\
  fusermount_socket_for_child socket true false = None.
Proof. repeat split. Qed.

(* An untruncated reply containing exactly one descriptor can supply the
   channel. Here the descriptors are already classified as SCM_RIGHTS.
   A refusal before attachment leaves an idle grant eligible for return. *)
Definition fusermount_reply_channel (has_payload truncated : bool) (rights : list nat) :=
  if has_payload && negb truncated then
    match rights with device :: nil => Some device | _ => None end
  else None.

Theorem fusermount_reply_requires_one_complete_descriptor payload truncated rights device :
  fusermount_reply_channel payload truncated rights = Some device <->
  payload = true /\ truncated = false /\ rights = device :: nil.
Proof.
  split.
  - unfold fusermount_reply_channel.
    destruct payload, truncated; simpl; try discriminate.
    destruct rights as [|fd [|next rest]]; try discriminate.
    intros H. inversion H. auto.
  - intros (-> & -> & ->). reflexivity.
Qed.

Theorem refused_unattached_fusermount_preserves_idle_return rights :
  fusermount_reply_channel false false rights = None /\ may_return Idle true = true.
Proof. split; reflexivity. Qed.

(* Canceling the read-only setup check leaves the idle grant unused. *)
Definition native_setup_view ready stopped := ready && negb stopped.

Theorem native_setup_stop_refuses_attachment_and_permits_idle_return ready same mount empty :
  native_mount_admits (native_setup_view ready true) same mount empty false = false /\
  may_return Idle true = true.
Proof. destruct ready; split; reflexivity. Qed.

(* The original attempt may commit after the holder stops waiting. A
   status miss is not a withdrawal, and status alone is not a receipt. *)
Inductive DirectStop := ReservationUnconfirmed | ReturnUnconfirmed | UnusedGrantReturned.

Definition direct_stop_status (exact_row exact_receipt : bool) :=
  if exact_row then
    if exact_receipt then UnusedGrantReturned else ReturnUnconfirmed
  else ReservationUnconfirmed.

Theorem direct_stop_reports_only_exact_return exact_row exact_receipt :
  direct_stop_status exact_row exact_receipt = UnusedGrantReturned ->
  exact_row = true /\ exact_receipt = true.
Proof. destruct exact_row, exact_receipt; simpl; intuition discriminate. Qed.

Theorem direct_stop_without_row_stays_unconfirmed exact_receipt :
  direct_stop_status false exact_receipt = ReservationUnconfirmed.
Proof. reflexivity. Qed.

(* One attachment, one grant. Quiet steps include routing failures. The
   trace ends at the deadline or at completion. The history contains only
   committed events; seeing a recall is not a release. *)
Definition finish_mount s unmounted cap hist trace :=
  if may_return s unmounted then
    List.fold_left (RecallWorker.step cap hist) trace RecallWorker.Watching
  else RecallWorker.Watching.

Theorem unmount_retries_need_exact_receipt s unmounted cap hist trace p i :
  finish_mount s unmounted cap hist trace = RecallWorker.Reported p i ->
  s = Idle /\ unmounted = true /\ RecallWorker.round p < i /\
  List.In (ReleaseReceipt.Returned (RecallWorker.key p) i) hist.
Proof.
  unfold finish_mount. destruct s, unmounted; simpl; try discriminate.
  intros E. split; [reflexivity|]. split; [reflexivity|].
  remember RecallWorker.Watching as start.
  assert (W : RecallWorker.owns_watch start = true) by now subst.
  clear Heqstart. revert start W E.
  induction trace as [|event rest IH]; intros start W E.
  - simpl in E. subst. discriminate.
  - simpl in E. destruct (RecallWorker.owns_watch
        (RecallWorker.step cap hist start event)) eqn:N.
    + exact (IH _ N E).
    + destruct (RecallWorker.release_watch_needs_exact_ack _ _ _ _ W N)
        as [q [j [_ [_ [L [H R]]]]]].
      rewrite R, RecallWorker.worker_receipt_final in E.
      inversion E; subst. auto.
Qed.

(* Returning a card writer needs both consumer fences. A drained file
   protocol cannot certify isolation of old PCIe DMA and MAC traffic. *)
Definition finish_card s destroyed lanes_drained platform_retired cap hist trace :=
  finish_mount s (destroyed && lanes_drained && platform_retired) cap hist trace.

Theorem card_return_requires_drained_lanes_platform_and_receipt
    s destroyed lanes_drained platform_retired cap hist trace p i :
  finish_card s destroyed lanes_drained platform_retired cap hist trace = RecallWorker.Reported p i ->
  s = Idle /\ destroyed = true /\ lanes_drained = true /\ platform_retired = true /\
  RecallWorker.round p < i /\ List.In (ReleaseReceipt.Returned (RecallWorker.key p) i) hist.
Proof.
  unfold finish_card. intros H. apply unmount_retries_need_exact_receipt in H.
  destruct H as (-> & H & R & K).
  apply andb_true_iff in H as (H & ->).
  apply andb_true_iff in H as (-> & ->).
  repeat split; assumption.
Qed.

(* An explicitly retired, dead guest cannot use its volatile handles again.
   This is independent of DESTROY, but never skips transport or edit drain. *)
Definition abandon_card_guest s guest_stopped clean_lanes platform_retired cap hist trace :=
  finish_mount s (guest_stopped && clean_lanes && platform_retired) cap hist trace.

Theorem abandoned_card_guest_requires_idle_fenced_exact_return
    s guest_stopped clean_lanes platform_retired cap hist trace p i :
  abandon_card_guest s guest_stopped clean_lanes platform_retired cap hist trace =
    RecallWorker.Reported p i ->
  s = Idle /\ guest_stopped = true /\ clean_lanes = true /\ platform_retired = true /\
  RecallWorker.round p < i /\ List.In (ReleaseReceipt.Returned (RecallWorker.key p) i) hist.
Proof.
  unfold abandon_card_guest. intros H. apply unmount_retries_need_exact_receipt in H.
  destruct H as (-> & H & R & K).
  apply andb_true_iff in H as (H & ->).
  apply andb_true_iff in H as (-> & ->).
  repeat split; assumption.
Qed.

Print Assumptions abandoned_card_guest_requires_idle_fenced_exact_return.

(* Startup refusal does not report a card handback. An attempted grant
   send counts as exposure, even if the manager did not acknowledge it. *)
Definition return_unused_card s exposed cap hist trace :=
  finish_mount s (negb exposed) cap hist trace.

Theorem unused_card_return_requires_no_exposure s exposed cap hist trace p i :
  return_unused_card s exposed cap hist trace = RecallWorker.Reported p i ->
  s = Idle /\ exposed = false /\ RecallWorker.round p < i /\
  List.In (ReleaseReceipt.Returned (RecallWorker.key p) i) hist.
Proof.
  unfold return_unused_card. intros H. apply unmount_retries_need_exact_receipt in H.
  destruct H as (-> & E & R & K).
  apply negb_true_iff in E. repeat split; assumption.
Qed.

(* Ready on the private manager stream is not a BOOT attempt. An attempted
   serial write counts as exposure even if its acknowledgement is missing. *)
Definition abandon_prepared_card s (ready : bool) attempted cap hist trace :=
  if ready then return_unused_card s attempted cap hist trace
  else RecallWorker.Watching.

Theorem prepared_card_return_requires_no_boot s ready attempted cap hist trace p i :
  abandon_prepared_card s ready attempted cap hist trace = RecallWorker.Reported p i ->
  ready = true /\ attempted = false /\ s = Idle /\
  RecallWorker.round p < i /\ List.In (ReleaseReceipt.Returned (RecallWorker.key p) i) hist.
Proof.
  unfold abandon_prepared_card. destruct ready; [|discriminate].
  intro H. apply unused_card_return_requires_no_exposure in H. tauto.
Qed.

(* Before starting either owner, a dual launcher checks both saved histories.
   This observation is not a grant. A later owner must still lock its record
   and obtain current authority. *)
Definition start_card_owners block_history file_history :=
  block_history && file_history.

Theorem invalid_card_history_starts_no_owner block_history file_history :
  block_history = false \/ file_history = false ->
  start_card_owners block_history file_history = false.
Proof. destruct block_history, file_history; simpl; intuition discriminate. Qed.

Definition serve_card_owner block_history file_history locked authorized :=
  start_card_owners block_history file_history && locked && authorized.

Theorem card_history_check_does_not_replace_authority block_history file_history locked authorized :
  serve_card_owner block_history file_history locked authorized = true ->
  locked = true /\ authorized = true.
Proof. unfold serve_card_owner. repeat rewrite andb_true_iff. tauto. Qed.

(* Collect the complete prepared block grant before opening an independent
   filesystem writer. A failed block startup leaves no new file reservation. *)
Definition start_card_file block_history file_history block_ready :=
  start_card_owners block_history file_history && block_ready.

Theorem card_file_start_requires_prepared_block block_history file_history block_ready :
  start_card_file block_history file_history block_ready = true -> block_ready = true.
Proof. unfold start_card_file. intros H. now apply andb_true_iff in H as [_ H]. Qed.

Print Assumptions invalid_card_history_starts_no_owner.
Print Assumptions card_history_check_does_not_replace_authority.
Print Assumptions card_file_start_requires_prepared_block.

(* A synced checkpoint represents a permit minted after local drain. Recovery
   loads the exact authenticated grant from the private holder directory. It
   can only replay that return, never recreate the mount or admission gate. *)
Definition saved_drain s unmounted drained synced (grant : nat) :=
  if may_return s unmounted && drained && synced then Some grant else None.
Definition replay_drain (saved : option nat) authenticated requested :=
  match saved with
  | Some grant => if authenticated && (grant =? requested) then Some grant else None
  | None => None
  end.

(* The private card history binds a session to one quorum grant. Recovery
   verifies that binding separately from authenticating the saved drain. *)
Definition reconcile_card_return (saved : option nat) authenticated
    (session requested_session floor grant : nat) exact_scope (receipt : option nat) :=
  match replay_drain saved authenticated grant, receipt with
  | Some _, Some committed =>
      if exact_scope && (session =? requested_session) && (floor <? committed)
      then Some committed else None
  | _, _ => None
  end.

Theorem card_recovery_requires_exact_drain_and_advancing_receipt
    saved authenticated session requested_session floor grant exact_scope receipt committed :
  reconcile_card_return saved authenticated session requested_session floor grant exact_scope receipt
    = Some committed ->
  saved = Some grant /\ authenticated = true /\ exact_scope = true /\
  session = requested_session /\ receipt = Some committed /\ floor < committed.
Proof.
  unfold reconcile_card_return, replay_drain.
  destruct saved as [g|]; simpl; [|discriminate].
  destruct authenticated; simpl; [|discriminate].
  destruct (g =? grant) eqn:G; [|discriminate].
  destruct receipt as [r|], exact_scope; simpl; try discriminate.
  destruct (session =? requested_session) eqn:S; simpl; try discriminate.
  destruct (floor <? r) eqn:F; try discriminate.
  apply Nat.eqb_eq in G, S. apply Nat.ltb_lt in F.
  intros E. inversion E. subst. repeat split; assumption || reflexivity.
Qed.

Theorem filesystem_replay_requires_synced_exact_drain s unmounted drained synced grant authenticated requested g :
  replay_drain (saved_drain s unmounted drained synced grant) authenticated requested = Some g ->
  s = Idle /\ unmounted = true /\ drained = true /\ synced = true /\
  authenticated = true /\ requested = grant /\ g = grant.
Proof.
  destruct s, unmounted, drained, synced, authenticated; simpl; try discriminate.
  destruct (grant =? requested) eqn:E; try discriminate.
  apply Nat.eqb_eq in E. intros H. inversion H. subst. repeat split.
Qed.

Theorem filesystem_saved_drain_requires_committed_receipt s unmounted drained synced grant authenticated requested g cap hist r :
  replay_drain (saved_drain s unmounted drained synced grant) authenticated requested = Some g ->
  ReleaseReceipt.lookup g (ReleaseReceipt.cache cap hist) = Some r ->
  g = grant /\ List.In (ReleaseReceipt.Returned requested (snd r)) hist.
Proof.
  intros S H. apply filesystem_replay_requires_synced_exact_drain in S.
  destruct S as (_ & _ & _ & _ & _ & -> & ->).
  split; [reflexivity|]. exact (proj2 (ReleaseReceipt.ack_requires_exact_release _ _ _ _ H)).
Qed.

Theorem pending_resolves_only_after_exact_quorum exact quorum :
  resolve Pending exact quorum = Idle -> exact = true /\ quorum = true.
Proof. simpl. destruct (exact && quorum) eqn:E; [now apply andb_true_iff in E|discriminate]. Qed.

(* History, not authority. An inode check cannot submit an edit. A write
   blocked by an earlier pending request must not be attributed to this one.
   Keep the phase with the slot and error class, never the operands. *)
Inductive write_step := InodeCheck | EditStep.
Inductive edit_phase := Preparing | Connecting | Sending (reused : bool)
                      | Receiving (reused : bool) | CheckingDecision.

(* A trace ends without a decision, including cancellation at any point.
   No new request can replace an older one. Sending marks entry into the
   first frame write, even if the transport never reports a byte count. *)
Definition enters_send p :=
  match p with Preparing | Connecting => false | _ => true end.
Fixpoint interrupted_edit (saved : option nat) request trace :=
  match trace with
  | nil => saved
  | p :: rest =>
      let next := match saved with
                  | Some _ => saved
                  | None => if enters_send p then Some request else None
                  end in
      interrupted_edit next request rest
  end.

Theorem interrupted_edit_keeps_pending prior request trace :
  interrupted_edit (Some prior) request trace = Some prior.
Proof. induction trace; simpl; auto. Qed.

Theorem interrupted_edit_exact request trace :
  interrupted_edit None request trace =
  if existsb enters_send trace then Some request else None.
Proof.
  induction trace as [|p rest IH]; [reflexivity|].
  cbn [interrupted_edit existsb]. destruct (enters_send p); simpl.
  - apply interrupted_edit_keeps_pending.
  - exact IH.
Qed.

Record failed_attempt := Attempt { slot : nat; error_kind : nat; phase : option edit_phase }.
Record write_failure := Failure { step : write_step; pending_at_error : bool;
                                  route : option failed_attempt }.
Definition remember_write (prior : option write_failure) before after at_step eio failed_route :=
  match prior, before, eio with
  | None, Idle, true =>
      match at_step, after with
      | InodeCheck, Idle => Some (Failure InodeCheck false failed_route)
      | EditStep, Pending => Some (Failure EditStep true failed_route)
      | EditStep, Idle => Some (Failure EditStep false failed_route)
      | _, _ => None
      end
  | _, _, _ => prior
  end.

Theorem first_write_failure_sticks first before after at_step eio r :
  remember_write (Some first) before after at_step eio r = Some first.
Proof. reflexivity. Qed.
Theorem write_report_pending_exact before after at_step eio r recorded :
  remember_write None before after at_step eio r = Some recorded ->
  before = Idle /\ eio = true /\ step recorded = at_step /\ route recorded = r /\
  (pending_at_error recorded = true <-> at_step = EditStep /\ after = Pending).
Proof.
  destruct before, after, at_step, eio; simpl; try discriminate;
    intros [= <-]; simpl; intuition discriminate.
Qed.

(* The checked names leaf supplies an inode, or None for a missing
   name. Each verified inode row supplies its identity and payload size.
   The same names leaf supplies the link count. A failed data frame is
   None, distinct from a successful lookup of a missing name. *)
Section NameLookup.
Variable wanted : option nat.
Variable links : nat -> nat.
Definition file_match (r : nat * nat) :=
  match wanted with Some n => fst r =? n | None => false end.
Definition file_info (r : nat * nat) := (fst r, snd r, links (fst r)).
Fixpoint capture_name (frames : list (option (nat * nat)))
    : option (option (nat * nat * nat)) :=
  match frames with
  | nil => Some None
  | None :: _ => None
  | Some row :: rest =>
      match capture_name rest with
      | None => None
      | Some later => Some (if file_match row then Some (file_info row) else later)
      end
  end.
Definition checked_name s majority exact_root retained_ok frames :=
  if may_observe s && majority && exact_root && retained_ok
  then capture_name frames else None.
Theorem verified_name_matches_probe rows :
  checked_name Idle true true true (map (@Some (nat * nat)) rows) =
  Some (option_map file_info (find file_match rows)).
Proof.
  unfold checked_name. induction rows as [|r rs IH]; simpl in *; [reflexivity|].
  rewrite IH. now destruct (file_match r).
Qed.
Theorem damaged_frame_blocks_name s majority exact_root retained_ok prefix suffix :
  checked_name s majority exact_root retained_ok (prefix ++ None :: suffix) = None.
Proof.
  unfold checked_name. destruct (_ && _); [|reflexivity].
  induction prefix as [|[r|] rest IH]; simpl; auto. now rewrite IH.
Qed.
Theorem name_reply_requires_verified_view s majority exact_root retained_ok frames reply :
  checked_name s majority exact_root retained_ok frames = Some reply ->
  s = Idle /\ majority = true /\ exact_root = true /\ retained_ok = true.
Proof.
  unfold checked_name. destruct (_ && _) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct s; simpl in E; intuition discriminate.
Qed.
End NameLookup.

(* Lengths count bytes. Lookup uses zero for the unused second length.
   None means ENAMETOOLONG, not a verified absence or a failed quorum.
   An admitted operation retains its own result, including failures. *)
Definition component_check {A : Type} (src dst : nat) (result : A) :=
  if (src <=? 255) && (dst <=? 255) then Some result else None.

Theorem component_limit_exact {A : Type} src dst (result : A) :
  (component_check src dst result = None <-> 255 < src \/ 255 < dst) /\
  (component_check src dst result = Some result <-> src <= 255 /\ dst <= 255).
Proof.
  unfold component_check.
  destruct (Nat.leb_spec0 src 255), (Nat.leb_spec0 dst 255);
    simpl; intuition (try discriminate; lia).
Qed.

(* The adapter captures the previously verified ordered rows at open. The
   existing DirectoryPage theorems apply only after fresh admission. *)
Definition directory_rows {A} s majority (captured : list A) :=
  if may_observe s && majority then Some captured else None.
Theorem directory_reply_is_captured {A} s majority (capture reply : list A) :
  directory_rows s majority capture = Some reply ->
  s = Idle /\ majority = true /\ reply = capture.
Proof. destruct s, majority; simpl; try discriminate. intros [= <-]. auto. Qed.
Theorem minority_never_serves_directory {A} s (capture : list A) :
  directory_rows s false capture = None.
Proof. now destruct s. Qed.

Definition finish_native_listing {A} stop_ready s majority (capture : list A) :=
  (s, if stop_ready : bool then None else directory_rows s majority capture).

Theorem stopped_listing_publishes_no_names_and_preserves_return_gate
    {A} s majority (capture : list A) destroyed :
  snd (finish_native_listing true s majority capture) = None /\
  may_return (fst (finish_native_listing true s majority capture)) destroyed =
    may_return s destroyed.
Proof. split; reflexivity. Qed.

Theorem live_listing_still_needs_fresh_majority {A} stopped s majority (capture reply : list A) :
  snd (finish_native_listing stopped s majority capture) = Some reply ->
  stopped = false /\ s = Idle /\ majority = true /\ reply = capture.
Proof.
  destruct stopped; simpl; try discriminate.
  intro H. split; [reflexivity | exact (directory_reply_is_captured _ _ _ _ H)].
Qed.

(* File and directory sync share the exact retry and final barrier. A
   directory capture is only a handle check here, never a durability token. *)
Definition directory_sync live s exact retry_majority barrier_majority :=
  live && may_observe (resolve s exact retry_majority) && barrier_majority.

Theorem directory_sync_requires_live_handle_and_fresh_barrier live s exact retry majority :
  directory_sync live s exact retry majority = true -> live = true /\ majority = true.
Proof.
  unfold directory_sync. intro H. apply andb_true_iff in H as [H M].
  apply andb_true_iff in H as [L _]. now split.
Qed.

Theorem pending_directory_sync_requires_exact_quorum live exact retry majority :
  directory_sync live Pending exact retry majority = true -> exact = true /\ retry = true.
Proof.
  unfold directory_sync; cbn. destruct (exact && retry) eqn:E.
  - intro H. now apply andb_true_iff in E.
  - rewrite andb_false_r. discriminate.
Qed.

(* The attachment fixes the root permissions and identity. They contain
   no selected-view data. A pending open can reach fsyncdir, but cannot
   obtain a capture. Closing it does not change the queue. *)
Definition root_attr (fixed : nat) s (barrier : bool) :=
  match s with
  | Pending => Some fixed
  | Idle => if barrier then Some fixed else None
  | Closed => None
  end.
Inductive root_handle := SyncOnly | Captured (rows : list nat).
Definition open_root s (admitted majority : bool) rows :=
  if admitted then
    match s with
    | Pending => Some SyncOnly
    | Idle => if majority then Some (Captured rows) else None
    | Closed => None
    end
  else None.
Definition root_page h s majority :=
  match h with
  | SyncOnly => None
  | Captured rows => directory_rows s majority rows
  end.

(* Only a fresh capture waits on quorum. A pending edit can still open
   a sync-only handle without capturing names or resolving the edit. *)
Definition native_open_root s stopped admitted majority rows :=
  match s with
  | Idle => if stopped : bool then None else open_root s admitted majority rows
  | _ => open_root s admitted majority rows
  end.

Theorem stopped_capture_returns_no_handle admitted majority rows :
  native_open_root Idle true admitted majority rows = None.
Proof. reflexivity. Qed.

Theorem stop_does_not_change_sync_only_open stopped admitted majority rows :
  native_open_root Pending stopped admitted majority rows = open_root Pending admitted majority rows.
Proof. reflexivity. Qed.

Theorem pending_open_never_serves fixed admitted barrier rows h later majority :
  open_root Pending admitted barrier rows = Some h ->
  root_attr fixed Pending barrier = Some fixed /\ admitted = true /\
  h = SyncOnly /\ root_page h later majority = None.
Proof. destruct admitted; simpl; [intros [= <-]; auto | discriminate]. Qed.

Theorem root_page_needs_two_admissions s admitted first rows h later majority reply :
  open_root s admitted first rows = Some h -> root_page h later majority = Some reply ->
  s = Idle /\ admitted = true /\ first = true /\ later = Idle /\
  majority = true /\ reply = rows.
Proof.
  destruct admitted, s, first; simpl; try discriminate; intros [= <-];
    simpl; try discriminate; intro H; apply directory_reply_is_captured in H; intuition.
Qed.

Theorem recovery_sync_exact live exact retry majority :
  directory_sync live Pending exact retry majority = true <->
  live = true /\ exact = true /\ retry = true /\ majority = true.
Proof. destruct live, exact, retry, majority; simpl; intuition discriminate. Qed.

(* Only a read-only observation can cross an election. An interrupted sweep
   is not a partial confirmation. Its pair of closed routes permits waiting
   but supplies no votes or edit decision to a later sweep. *)
Inductive barrier_trace :=
| Answer (fresh_majority : bool)
| Miss (only_interrupts two_closed in_time : bool) (later : barrier_trace).
Fixpoint barrier_ok (fuel : nat) trace :=
  match trace with
  | Answer fresh => fresh
  | Miss interrupted closed timely rest =>
      match fuel with
      | O => false
      | S n => interrupted && closed && timely && barrier_ok n rest
      end
  end.
Fixpoint final_answer trace :=
  match trace with Answer fresh => fresh | Miss _ _ _ rest => final_answer rest end.
Fixpoint sweeps trace :=
  match trace with Answer _ => 1 | Miss _ _ _ rest => S (sweeps rest) end.
Theorem sync_recheck_bounded fuel trace :
  barrier_ok fuel trace = true -> final_answer trace = true /\ sweeps trace <= S fuel.
Proof.
  revert trace. induction fuel; intros [fresh|i p t rest]; simpl; try discriminate.
  - intro H. split; [assumption|lia].
  - intro H. split; [assumption|lia].
  - rewrite andb_true_iff. intros [_ H]. apply IHfuel in H as [F L]. split; [assumption|lia].
Qed.
Theorem sync_recheck_needs_pair fuel i p t rest :
  barrier_ok fuel (Miss i p t rest) = true -> i = true /\ p = true /\ t = true.
Proof. destruct fuel; simpl; try discriminate. repeat rewrite andb_true_iff. tauto. Qed.
Definition mount_after_cut s (refused : bool) trace :=
  may_observe s && barrier_ok (if refused then 3 else 0) trace.

Theorem mount_after_cut_needs_majority s refused trace :
  mount_after_cut s refused trace = true ->
  s = Idle /\ final_answer trace = true /\ sweeps trace <= 4 /\
  (refused = false -> sweeps trace = 1).
Proof.
  unfold mount_after_cut. destruct s; simpl; try discriminate.
  intro H. apply sync_recheck_bounded in H as [F L].
  destruct refused, trace; simpl in *; intuition lia.
Qed.

(* Native setup has one extra slot. Only an eligible miss can lead to
   another sweep, and in_time still uses the original deadline. *)
Definition native_mount_after_cut s (refused : bool) trace :=
  may_observe s && barrier_ok (if refused then 4 else 0) trace.

Theorem native_mount_after_cut_needs_majority s refused trace :
  native_mount_after_cut s refused trace = true ->
  s = Idle /\ final_answer trace = true /\ sweeps trace <= 5 /\
  (refused = false -> sweeps trace = 1).
Proof.
  unfold native_mount_after_cut. destruct s; simpl; try discriminate.
  intro H. apply sync_recheck_bounded in H as [F L].
  destruct refused, trace; simpl in *; intuition lia.
Qed.

Theorem native_mount_final_recheck timely :
  let final := Miss true true timely (Answer true) in
  let trace := Miss true true true (Miss true true true (Miss true true true final)) in
  mount_after_cut Idle true trace = false /\ native_mount_after_cut Idle true trace = timely.
Proof. destruct timely; split; reflexivity. Qed.

Definition open_root_after_cut s admitted (refused : bool) trace rows :=
  open_root s admitted (barrier_ok (if refused then 3 else 0) trace) rows.

Theorem fresh_capture_needs_majority s admitted refused trace rows capture :
  open_root_after_cut s admitted refused trace rows = Some (Captured capture) ->
  s = Idle /\ admitted = true /\ capture = rows /\ final_answer trace = true /\
  sweeps trace <= 4 /\ (refused = false -> sweeps trace = 1).
Proof.
  unfold open_root_after_cut, open_root. destruct admitted, s; try discriminate.
  destruct (barrier_ok (if refused then 3 else 0) trace) eqn:B; try discriminate.
  apply sync_recheck_bounded in B as [F L].
  intros [= <-]. destruct refused, trace; simpl in *; intuition lia.
Qed.

Definition retained_listing h s (refused : bool) trace :=
  root_page h s (barrier_ok (if refused then 3 else 0) trace).

Theorem retained_listing_needs_fresh_majority h s refused trace rows :
  retained_listing h s refused trace = Some rows ->
  h = Captured rows /\ s = Idle /\ final_answer trace = true /\
  sweeps trace <= 4 /\ (refused = false -> sweeps trace = 1).
Proof.
  unfold retained_listing. destruct h as [|before]; simpl; try discriminate.
  intro H. apply directory_reply_is_captured in H as [I [B <-]].
  apply sync_recheck_bounded in B as [F L].
  destruct refused, trace; simpl in *; intuition lia.
Qed.

Theorem sync_recheck_never_resolves_edit live exact retry trace :
  directory_sync live Pending exact retry (barrier_ok 3 trace) = true ->
  exact = true /\ retry = true /\ final_answer trace = true /\ sweeps trace <= 4.
Proof.
  intro H. pose proof (pending_directory_sync_requires_exact_quorum _ _ _ _ H) as E.
  apply directory_sync_requires_live_handle_and_fresh_barrier in H as [_ H].
  apply sync_recheck_bounded in H. tauto.
Qed.

(* Sync of a pending edit has two separate answers. Only the exact saved
   request may be retried. The first sweep in each phase is unconditional;
   both phases draw from the same three extra slots. *)
Definition pending_sync live exact receipt barrier :=
  directory_sync live Pending exact (barrier_ok 3 receipt)
    (barrier_ok (4 - sweeps receipt) barrier).

Inductive sync_failure := PendingEditFailure | BarrierFailure.

Inductive native_sync_reply := SyncConfirmed | SyncInterrupted | SyncFailed (phase : sync_failure).

Definition native_sync_result (pending exact confirmed stopped majority : bool) :=
  let after_confirmation :=
    if pending then resolve Pending exact confirmed else Idle in
  (after_confirmation,
   match after_confirmation with
   | Pending => SyncFailed PendingEditFailure
   | _ => if stopped then SyncInterrupted
          else if majority then SyncConfirmed else SyncFailed BarrierFailure
   end).

Theorem stopped_sync_does_not_replace_exact_confirmation exact confirmed majority :
  native_sync_result true exact confirmed true majority = (Idle, SyncInterrupted) <->
  exact = true /\ confirmed = true.
Proof. destruct exact, confirmed; simpl; intuition discriminate. Qed.

Theorem stopped_sync_barrier_is_not_a_sync_receipt majority :
  native_sync_result false false false true majority = (Idle, SyncInterrupted).
Proof. reflexivity. Qed.

(* Label the error where it occurred. A failed receipt cannot be confused
   with failure at the final barrier, even if both have the same errno. *)
Definition sync_failure_phase (pending confirmed majority : bool) : option sync_failure :=
  if pending && negb confirmed then Some PendingEditFailure
  else if majority then None else Some BarrierFailure.

Theorem sync_failure_labels pending confirmed majority :
  (sync_failure_phase pending confirmed majority = Some PendingEditFailure <->
   pending = true /\ confirmed = false) /\
  (sync_failure_phase pending confirmed majority = Some BarrierFailure <->
   (pending = false \/ confirmed = true) /\ majority = false).
Proof. destruct pending, confirmed, majority; simpl; intuition discriminate. Qed.

Inductive observation_failure := ObservationQuorum | ObservationLocalView.

Definition voter_observation (trace quorum view : bool) :=
  (quorum && view,
   if negb trace then None
   else if negb quorum then Some ObservationQuorum
   else if negb view then Some ObservationLocalView else None).

Theorem voter_observation_trace_preserves_result trace quorum view :
  fst (voter_observation trace quorum view) = (quorum && view).
Proof. reflexivity. Qed.

Theorem voter_observation_local_view_follows_quorum trace quorum view :
  snd (voter_observation trace quorum view) = Some ObservationLocalView <->
  trace = true /\ quorum = true /\ view = false.
Proof. destruct trace, quorum, view; simpl; intuition discriminate. Qed.

Theorem pending_sync_bounded live exact receipt barrier :
  pending_sync live exact receipt barrier = true ->
  live = true /\ exact = true /\ final_answer receipt = true /\
  final_answer barrier = true /\ sweeps receipt + sweeps barrier <= 5.
Proof.
  unfold pending_sync. intro H.
  pose proof (pending_directory_sync_requires_exact_quorum _ _ _ _ H) as [E R].
  apply directory_sync_requires_live_handle_and_fresh_barrier in H as [L B].
  apply sync_recheck_bounded in R as [F C].
  apply sync_recheck_bounded in B as [G D].
  repeat split; try assumption; lia.
Qed.

(* A retained read can wait only if the preferred route refused the
   connection. At every miss both other routes must have closed. Only
   the last sweep supplies the selected range, never a partial reply. *)
Definition retained_read s live exact (refused : bool) trace root expected wanted offset count rows :=
  let fuel := if refused then 3 else 0 in
  if may_observe s && live && exact && barrier_ok fuel trace then
    FilesystemRead.checked_range wanted offset count root expected rows
  else None.

Theorem retained_read_exact s live exact refused trace root expected wanted offset count rows bytes :
  retained_read s live exact refused trace root expected wanted offset count
    (map (@Some FilesystemRead.inode_row) rows) = Some bytes ->
  s = Idle /\ live = true /\ exact = true /\ final_answer trace = true /\
  sweeps trace <= 4 /\ (refused = false -> sweeps trace = 1) /\ root = expected /\
  bytes = option_map (FilesystemRead.payload_range offset count)
    (find (FilesystemRead.selected_row wanted) rows).
Proof.
  unfold retained_read. destruct s, live, exact; cbn [may_observe andb]; try discriminate.
  destruct (barrier_ok (if refused then 3 else 0) trace) eqn:B; try discriminate.
  rewrite FilesystemRead.verified_range_matches_lookup.
  destruct (root =? expected) eqn:E; try discriminate.
  apply Nat.eqb_eq in E. apply sync_recheck_bounded in B as [F L].
  intros [= <-]. destruct refused, trace; simpl in *; intuition lia.
Qed.

(* Outer None is a failed observation, not a negative dentry. Only the
   final verified namespace, including absence, can resolve the name. *)
Definition lookup_after_cut wanted links s exact_root retained_ok (refused : bool) trace frames :=
  checked_name wanted links s (barrier_ok (if refused then 3 else 0) trace)
    exact_root retained_ok frames.

Theorem lookup_after_cut_needs_verified_view wanted links s root retained refused trace frames result :
  lookup_after_cut wanted links s root retained refused trace frames = Some result ->
  s = Idle /\ root = true /\ retained = true /\ final_answer trace = true /\
  sweeps trace <= 4 /\ (refused = false -> sweeps trace = 1) /\
  capture_name wanted links frames = Some result.
Proof.
  unfold lookup_after_cut, checked_name.
  destruct (barrier_ok (if refused then 3 else 0) trace) eqn:B;
    destruct s, root, retained; cbn [may_observe andb]; try discriminate.
  intro H. apply sync_recheck_bounded in B as [F L].
  destruct refused, trace; simpl in *; intuition lia.
Qed.

(* Only the final verified name pair may inform a new submission. A
   pending rename still reuses its saved request rather than these names. *)
Definition rename_check_after_cut s (refused : bool) trace (pair : option (option nat * option nat)) :=
  if may_observe s && barrier_ok (if refused then 3 else 0) trace then pair else None.

Definition native_rename_check (stopped : bool) s refused trace pair :=
  if stopped then None else rename_check_after_cut s refused trace pair.

Theorem stopped_name_check_cannot_admit_rename s refused trace pair :
  native_rename_check true s refused trace pair = None.
Proof. reflexivity. Qed.

Theorem rename_check_needs_fresh_pair s refused trace pair result :
  rename_check_after_cut s refused trace pair = Some result ->
  s = Idle /\ final_answer trace = true /\ sweeps trace <= 4 /\
  (refused = false -> sweeps trace = 1) /\ pair = Some result.
Proof.
  unfold rename_check_after_cut. destruct s; simpl; try discriminate.
  destruct (barrier_ok (if refused then 3 else 0) trace) eqn:B; try discriminate.
  apply sync_recheck_bounded in B as [F L].
  destruct refused, trace; simpl in *; intuition lia.
Qed.

(* The overwrite uses a zero-length inode observation before submission.
   A failed sweep consumes no edit. Only the final checked inode can
   supply the size used by the kernel-size fence. *)
Definition checked_inode_size s live wanted fuel trace (reply : option (nat * nat)) :=
  if may_observe s && live && barrier_ok fuel trace then
    match reply with
    | Some (inode, size) => if Nat.eqb inode wanted then Some size else None
    | None => None
    end
  else None.
Lemma checked_inode_size_exact s live wanted fuel trace reply size :
  checked_inode_size s live wanted fuel trace reply = Some size ->
  s = Idle /\ live = true /\ final_answer trace = true /\ sweeps trace <= S fuel /\
  reply = Some (wanted, size).
Proof.
  unfold checked_inode_size. destruct s, live; cbn [may_observe andb];
    try discriminate.
  destruct (barrier_ok fuel trace) eqn:B; try discriminate.
  destruct reply as [[inode n]|]; try discriminate.
  destruct (Nat.eqb inode wanted) eqn:E; try discriminate.
  apply Nat.eqb_eq in E. apply sync_recheck_bounded in B.
  intros [= <-]. subst inode. intuition.
Qed.

Definition overwrite_preflight s live wanted trace reply :=
  checked_inode_size s live wanted (length QuorumCut.inode_rechecks) trace reply.

Definition native_overwrite_preflight (stopped : bool) s live wanted trace reply :=
  if stopped then None else overwrite_preflight s live wanted trace reply.

Theorem stopped_write_inode_check_cannot_admit_overwrite s live wanted trace reply :
  native_overwrite_preflight true s live wanted trace reply = None.
Proof. reflexivity. Qed.

Theorem overwrite_requires_fresh_inode s live wanted trace reply size :
  overwrite_preflight s live wanted trace reply = Some size ->
  s = Idle /\ live = true /\ final_answer trace = true /\ sweeps trace <= 5 /\
  reply = Some (wanted, size).
Proof. apply checked_inode_size_exact. Qed.

Definition mounted_inode_size s live wanted (refused : bool) trace reply :=
  checked_inode_size s live wanted (if refused then 3 else 0) trace reply.
Theorem mounted_inode_size_needs_fresh_inode s live wanted refused trace reply size :
  mounted_inode_size s live wanted refused trace reply = Some size ->
  s = Idle /\ live = true /\ final_answer trace = true /\ sweeps trace <= 4 /\
  (refused = false -> sweeps trace = 1) /\ reply = Some (wanted, size).
Proof.
  unfold mounted_inode_size. intro H.
  apply checked_inode_size_exact in H as (I & L & F & B & E).
  destruct refused, trace; simpl in *; intuition lia.
Qed.

(* A handle can pin only the inode verified by the final quorum. *)
Definition ordinary_open s live (room : bool) wanted refused trace reply :=
  if room then option_map (fun _ => wanted) (mounted_inode_size s live wanted refused trace reply)
  else None.

Theorem ordinary_open_needs_fresh_inode s live room wanted refused trace reply inode :
  ordinary_open s live room wanted refused trace reply = Some inode ->
  s = Idle /\ live = true /\ room = true /\ final_answer trace = true /\
  sweeps trace <= 4 /\ (refused = false -> sweeps trace = 1) /\
  exists size, reply = Some (inode, size) /\ inode = wanted.
Proof.
  unfold ordinary_open. destruct room; try discriminate.
  destruct (mounted_inode_size s live wanted refused trace reply) as [size|] eqn:E;
    try discriminate.
  apply mounted_inode_size_needs_fresh_inode in E as (I & L & A & F & R & V).
  intros [= <-]. repeat split; try assumption. now exists size.
Qed.

(* Stopping a native metadata observation does not settle a pending edit. *)
Definition finish_native_metadata {A} (stopped : bool) (s : state) (verified : option A) :=
  (s, if stopped then None else verified).

Theorem stopped_metadata_publishes_no_result_and_preserves_return_gate
    {A} s (verified : option A) destroyed :
  snd (finish_native_metadata true s verified) = None /\
  may_return (fst (finish_native_metadata true s verified)) destroyed = may_return s destroyed.
Proof. split; reflexivity. Qed.

Definition native_root_attr fixed s barrier stopped :=
  match s with
  | Idle => snd (finish_native_metadata stopped s (root_attr fixed s barrier))
  | _ => root_attr fixed s barrier
  end.

Theorem stopped_root_observation_preserves_fixed_recovery_attrs fixed barrier :
  native_root_attr fixed Idle barrier true = None /\
  native_root_attr fixed Pending barrier true = Some fixed.
Proof. split; reflexivity. Qed.

(* Resize shares the overwrite observation, not the edit. Only the last
   sweep can supply an inode. Some false skips the edit at equal size. *)
Definition resize_preflight s live fenced wanted trace reply target :=
  option_map (fun current => negb (Nat.eqb current target))
    (overwrite_preflight s (live && negb fenced) wanted trace reply).

Definition native_resize_preflight stopped s live fenced wanted trace reply target :=
  option_map (fun current => negb (Nat.eqb current target))
    (native_overwrite_preflight stopped s (live && negb fenced) wanted trace reply).

Theorem stopped_resize_inode_check_cannot_admit_resize s live fenced wanted trace reply target :
  native_resize_preflight true s live fenced wanted trace reply target = None.
Proof. reflexivity. Qed.

Theorem resize_requires_fresh_inode s live fenced wanted trace reply target changed :
  resize_preflight s live fenced wanted trace reply target = Some changed ->
  s = Idle /\ live = true /\ fenced = false /\ final_answer trace = true /\
  sweeps trace <= 5 /\ exists n, reply = Some (wanted, n) /\ changed = negb (Nat.eqb n target).
Proof.
  unfold resize_preflight.
  destruct (overwrite_preflight _ _ _ _ _) as [n|] eqn:E; try discriminate.
  apply overwrite_requires_fresh_inode in E as [I [L [M [B R]]]].
  apply andb_true_iff in L as [L F]. apply negb_true_iff in F.
  intros [= <-]. repeat split; auto. exists n. auto.
Qed.

Theorem resize_skip_exact s live fenced wanted trace reply target :
  resize_preflight s live fenced wanted trace reply target = Some false <->
  s = Idle /\ live = true /\ fenced = false /\ barrier_ok (length QuorumCut.inode_rechecks) trace = true /\
  reply = Some (wanted, target).
Proof.
  unfold resize_preflight, overwrite_preflight, checked_inode_size. split.
  - destruct s, live, fenced; cbn [may_start may_observe andb negb]; try discriminate.
    destruct (barrier_ok (length QuorumCut.inode_rechecks) trace) eqn:B; try discriminate.
    destruct reply as [[inode n]|]; try discriminate.
    destruct (Nat.eqb inode wanted) eqn:E; try discriminate.
    apply Nat.eqb_eq in E. intros [= H]. apply negb_false_iff in H.
    apply Nat.eqb_eq in H. subst. auto.
  - intros (-> & -> & -> & B & ->). rewrite B. simpl.
    now rewrite Nat.eqb_refl; simpl; rewrite Nat.eqb_refl.
Qed.

Theorem changed_length_needs_resize wanted current target trace :
  current <> target -> barrier_ok (length QuorumCut.inode_rechecks) trace = true ->
  resize_preflight Idle true false wanted trace (Some (wanted, current)) target = Some true.
Proof.
  intros H B. apply Nat.eqb_neq in H. unfold resize_preflight, overwrite_preflight, checked_inode_size.
  rewrite B. simpl. now rewrite Nat.eqb_refl; simpl; rewrite H.
Qed.

(* A forwarded SYNCFS has no handle. It runs the same queue barrier. A
   kernel-only return, even zero, supplies no owner result (None). *)
Definition mount_sync negotiated delivered s exact retry majority :=
  if negotiated && delivered then Some (directory_sync true s exact retry majority)
  else None.

Theorem pending_mount_sync_exact negotiated delivered exact retry majority :
  mount_sync negotiated delivered Pending exact retry majority = Some true <->
  negotiated = true /\ delivered = true /\ exact = true /\ retry = true /\ majority = true.
Proof.
  destruct negotiated, delivered, exact, retry, majority; simpl; intuition discriminate.
Qed.

Theorem mount_sync_refuses_minority s exact retry :
  mount_sync true true s exact retry false = Some false.
Proof. unfold mount_sync, directory_sync. now rewrite andb_false_r. Qed.

(* Linux did not receive a size change. Only resolution of the outstanding
   edit as a committed refusal can lift the fence. A later barrier alone
   cannot repair a stale kernel size, even if it succeeds. *)
Definition clear_size_fence s (decision : option bool) :=
  match s, decision with
  | Pending, Some false => true
  | _, _ => false
  end.

Theorem size_fence_lift_requires_unchanged_root s committed exact choice prior next root decision :
  FilesystemApply.apply_space_decision committed exact choice prior next = (root, decision) ->
  clear_size_fence s decision = true ->
  s = Pending /\ committed = true /\ exact = true /\
  choice = FilesystemApply.RefuseEdit /\ root = prior.
Proof.
  destruct s, decision as [[|]|]; simpl; try discriminate.
  intros H _. split; [reflexivity|].
  eapply FilesystemApply.storage_full_requires_committed_exact_decision. exact H.
Qed.

Theorem pending_no_space_clears_size_fence prior next :
  clear_size_fence Pending (snd (FilesystemApply.apply_space_decision
    true true FilesystemApply.RefuseEdit prior next)) = true.
Proof. reflexivity. Qed.

(* Snapshot the fence after serving and before consuming the queue. This
   classifies the need for a new mount, not success of a grant return. *)
Inductive size_notice := UnresolvedSize | NewMount.
Definition size_report stopped fenced s :=
  if stopped && fenced then
    match s with
    | Pending => Some UnresolvedSize
    | Idle => Some NewMount
    | Closed => None
    end
  else None.

Theorem size_report_before_return stopped fenced s notice :
  size_report stopped fenced s = Some notice <->
  stopped = true /\ fenced = true /\
  ((s = Pending /\ notice = UnresolvedSize /\ may_return s stopped = false) \/
   (s = Idle /\ notice = NewMount /\ may_return s stopped = true)).
Proof.
  destruct stopped, fenced, s, notice; simpl; intuition discriminate.
Qed.

Theorem exact_refusal_silences_size_report prior next s :
  let decision := snd (FilesystemApply.apply_space_decision
    true true FilesystemApply.RefuseEdit prior next) in
  size_report true (negb (clear_size_fence Pending decision)) s = None.
Proof. reflexivity. Qed.

(* The returned index is already confirmed for the exact grant. A mount
   error can carry it, but handback does not turn that error into success. *)
Definition stopped_mount_result serving_failed (returned : option nat) :=
  match serving_failed, returned with
  | true, Some index => (true, Some index)
  | false, Some _ => (false, None)
  | _, None => (true, None)
  end.

Theorem mount_error_reports_only_exact_return serving_failed returned index :
  stopped_mount_result serving_failed returned = (true, Some index) <->
  serving_failed = true /\ returned = Some index.
Proof. destruct serving_failed, returned; simpl; intuition congruence. Qed.

(* A pre-mount view failure can name a route, not a cause or a grant
   outcome. Later setup errors must not carry a failed-view diagnostic. *)
Definition mount_view_diagnostic (view_ok : bool) (first_failed_route : option nat) :=
  if view_ok then None else Some first_failed_route.

Theorem mount_view_diagnostic_requires_failed_view ready route reported :
  mount_view_diagnostic ready route = Some reported <->
  ready = false /\ route = reported.
Proof. destruct ready; simpl; intuition congruence. Qed.

Theorem mount_success_requires_confirmed_return serving_failed returned :
  fst (stopped_mount_result serving_failed returned) = false <->
  serving_failed = false /\ exists index, returned = Some index.
Proof.
  destruct serving_failed, returned as [index|]; simpl; split.
  - discriminate.
  - intros [H _]. discriminate.
  - discriminate.
  - intros [H _]. discriminate.
  - intros _. split; [reflexivity | now exists index].
  - reflexivity.
  - discriminate.
  - intros [_ [index H]]. discriminate.
Qed.

(* Local retention is a further admission for a captured directory, never
   an admission for the pending edit's sync-only recovery handle. *)
Definition bounded_root s handles majority cell rows :=
  match s with
  | Pending => open_root s handles majority rows
  | _ => open_root s (handles && cell) majority rows
  end.
Theorem pending_open_ignores_cache_credit majority cell rows :
  bounded_root Pending true majority cell rows = Some SyncOnly.
Proof. reflexivity. Qed.
Theorem bounded_capture_has_no_authority_from_cell handles majority cell rows h s reply :
  bounded_root Idle handles majority cell rows = Some h ->
  root_page h s false = Some reply -> False.
Proof. destruct handles, majority, cell; simpl; try discriminate.
  intros [= <-]. destruct s; discriminate.
Qed.
Theorem capture_weight_fits cap used added :
  used <= cap -> added <= cap - used -> used + added <= cap.
Proof. lia. Qed.
