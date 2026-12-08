(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* One key's projection of the validated raw replay prefix. The Pool uses
   distinct keys, globally orders the phase barriers, and keeps exclusive
   write authority. Record decoding, root coverage, and actual durability
   of the member barriers are outside this model. *)
Inductive event := Prepare | Commit | RetirePayload | RetireReceipt | Clear.
Definition protocol := [Prepare; Commit; RetirePayload; RetireReceipt; Clear].
Definition prefix (events : list event) := exists suffix, protocol = events ++ suffix.

Definition committed (events : list event) := 2 <= length events.
Definition payload_present (events : list event) := length events < 3.
Definition receipt_present (events : list event) := length events < 4.
Definition handoff_present (events : list event) := 0 < length events < 5.
Definition logically_present (events : list event) :=
  payload_present events /\ receipt_present events /\ ~ (committed events /\ handoff_present events).

Lemma replayable_prefix_bound events : prefix events -> length events <= 5.
Proof.
  intros [suffix H]. apply (f_equal (@length event)) in H.
  rewrite length_app in H. cbn in H. lia.
Qed.

Theorem prepare_does_not_hide_object events :
  prefix events -> ~ committed events -> logically_present events.
Proof. unfold logically_present, payload_present, receipt_present, committed; lia. Qed.

Theorem committed_never_resurrects events :
  prefix events -> committed events -> ~ logically_present events.
Proof.
  unfold logically_present, payload_present, receipt_present, handoff_present, committed.
  lia.
Qed.

Theorem unfinished_cleanup_keeps_handoff events :
  prefix events -> committed events ->
  (payload_present events \/ receipt_present events) -> handoff_present events.
Proof. unfold handoff_present, committed, payload_present, receipt_present; lia. Qed.

Theorem acknowledged_cleanup_removes_exact_pair events :
  prefix events -> length events = length protocol ->
  ~ payload_present events /\ ~ receipt_present events /\ ~ handoff_present events.
Proof. unfold protocol, payload_present, receipt_present, handoff_present; cbn; lia. Qed.
