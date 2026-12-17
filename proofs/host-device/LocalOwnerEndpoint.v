(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Relations.Relation_Operators.

(* The exclusive Pool claim also protects the local endpoint names. Once
   retirement is attempted, the old owner surrenders the right to touch the
   paths, whether both unlinks succeed or an error is reported. The export
   reply and thread join do not require the names after sockets are accepted. *)
Inductive Handoff := OldEndpoint | OldRetired (unlinked : bool)
  | ClaimReleased (unlinked : bool) | SuccessorEndpoint.

Inductive Step : Handoff -> Handoff -> Prop :=
  | retire_endpoint removed : Step OldEndpoint (OldRetired removed)
  | release_claim removed : Step (OldRetired removed) (ClaimReleased removed)
  | publish_successor removed : Step (ClaimReleased removed) SuccessorEndpoint.

Definition old_may_unlink (s : Handoff) : bool :=
  match s with OldEndpoint => true | _ => false end.

Definition old_holds_claim (s : Handoff) : bool :=
  match s with OldEndpoint | OldRetired _ => true | _ => false end.

Theorem old_unlink_requires_claim s :
  old_may_unlink s = true -> old_holds_claim s = true.
Proof. now destruct s. Qed.

Theorem retirement_is_terminal_for_old_path_access s t :
  clos_refl_trans _ Step s t -> old_may_unlink s = false -> old_may_unlink t = false.
Proof.
  intro H. induction H; auto. inversion H; simpl; auto.
Qed.

Theorem successor_publication_has_no_old_unlink_step t :
  ~ Step SuccessorEndpoint t.
Proof. intro H. now inversion H. Qed.

Print Assumptions old_unlink_requires_claim.
Print Assumptions retirement_is_terminal_for_old_path_access.
Print Assumptions successor_publication_has_no_old_unlink_step.

(* The listener is not an accepted stream. Dropping it stops new admission
   without releasing the Pool, retiring its paths, or consuming accepted
   replies. The transport must give new connects and unaccepted peers a
   terminal error once its last listening descriptor closes. *)
Record AdminTransport := {
  listening : bool;
  accepted : nat;
  handoff : Handoff
}.

Definition close_listener (s : AdminTransport) :=
  {| listening := false; accepted := accepted s; handoff := handoff s |}.

Definition admit_client (s : AdminTransport) : option AdminTransport :=
  if listening s then Some {| listening := true;
                              accepted := S (accepted s); handoff := handoff s |}
  else None.

Theorem no_new_client_after_listener_close s :
  admit_client (close_listener s) = None.
Proof. reflexivity. Qed.

Theorem listener_close_preserves_replies_and_claim s :
  accepted (close_listener s) = accepted s /\
  old_holds_claim (handoff (close_listener s)) = old_holds_claim (handoff s).
Proof. split; reflexivity. Qed.

Print Assumptions no_new_client_after_listener_close.
Print Assumptions listener_close_preserves_replies_and_claim.

(* Connection admission and request admission are different steps. An open
   stream may carry no decoded request when the owner starts to drain.
   The shutdown flag is monotone. Request admission observes it only after
   decoding; once admitted, the request may finish on the same stream. *)
Inductive RequestProgress := AwaitingRequest | ExecutingRequest | ReplyReady.

Inductive RequestStep (draining : bool) : RequestProgress -> RequestProgress -> Prop :=
  | begin_request : draining = false -> RequestStep draining AwaitingRequest ExecutingRequest
  | finish_request : RequestStep draining ExecutingRequest ReplyReady.

Theorem no_late_request_dispatch next :
  ~ RequestStep true AwaitingRequest next.
Proof. intro H. now inversion H. Qed.

Theorem drain_preserves_admitted_reply :
  RequestStep true ExecutingRequest ReplyReady.
Proof. constructor. Qed.

Print Assumptions no_late_request_dispatch.
Print Assumptions drain_preserves_admitted_reply.

(* The accepted attach stream is also the reply stream. After the carrier
   has returned, cancel the read monitor before joining it. A read-side
   wake can look like EOF; it does not supply a new stop request, and the
   write half still serves the accepted reply. The OS supplies read-wake
   and write-half preservation for shutdown(Read) on the connected socket. *)
Inductive AttachRead := ReadTimeout | PeerInputOrLoss.
Definition report_disconnect cancelled observed :=
  match cancelled, observed with
  | false, PeerInputOrLoss => true
  | _, _ => false
  end.

Theorem local_read_wake_is_not_peer_disconnect observed :
  report_disconnect true observed = false.
Proof. now destruct observed. Qed.

Theorem uncancelled_monitor_preserves_peer_loss :
  report_disconnect false PeerInputOrLoss = true.
Proof. reflexivity. Qed.

Definition cancel_attach_read (s : RequestProgress) : option RequestProgress :=
  match s with
  | ReplyReady => Some ReplyReady
  | _ => None
  end.

Theorem cancel_read_needs_terminal_carrier_and_preserves_reply before after :
  cancel_attach_read before = Some after -> before = ReplyReady /\ after = ReplyReady.
Proof. destruct before; cbn; intro H; inversion H; auto. Qed.

Print Assumptions local_read_wake_is_not_peer_disconnect.
Print Assumptions uncancelled_monitor_preserves_peer_loss.
Print Assumptions cancel_read_needs_terminal_carrier_and_preserves_reply.

(* The wait only prompts the accept loop to recheck shutdown. It owns
   no accepted stream and makes no admission or endpoint changes. The
   kernel wakes the wait for readable backlog or at the existing tick. *)
Inductive ListenerWake := ConnectionReady | ListenerTick | ListenerInterrupted.
Inductive ListenerAction := RecheckAccept | EndAcceptLoop.

Definition after_listener_wait (draining : bool) (_ : ListenerWake) :=
  if draining then EndAcceptLoop else RecheckAccept.

Theorem listener_wake_does_not_override_shutdown wake :
  after_listener_wait true wake = EndAcceptLoop.
Proof. reflexivity. Qed.

Theorem ready_listener_retries_accept_without_another_tick :
  after_listener_wait false ConnectionReady = RecheckAccept.
Proof. reflexivity. Qed.

Print Assumptions listener_wake_does_not_override_shutdown.
Print Assumptions ready_listener_retries_accept_without_another_tick.
