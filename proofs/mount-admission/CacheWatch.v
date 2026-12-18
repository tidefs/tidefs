(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Model one observation after exact-Pool discovery. The native connection
   supplies the event; only a validated report carries an import identity. *)
Inductive Observation := QueueFull | OwnerBusy | ConnectionLost | Sample (import : nat).
Inductive Step := Stop | Skip (pinned : option nat) | Emit (import : nat).

Definition advance (pinned : option nat) (reader_open : bool) (event : Observation) : Step :=
  match event with
  | QueueFull | OwnerBusy => if reader_open then Skip pinned else Stop
  | ConnectionLost => Stop
  | Sample id =>
      if reader_open then
        match pinned with
        | None => Emit id
        | Some first => if Nat.eqb first id then Emit id else Stop
        end
      else Stop
  end.

Theorem queue_full_preserves_pin pinned : advance pinned true QueueFull = Skip pinned.
Proof. reflexivity. Qed.

Theorem closed_pipe_stops_during_gap pinned event :
  event = QueueFull \/ event = OwnerBusy -> advance pinned false event = Stop.
Proof. intros [-> | ->]; reflexivity. Qed.

Theorem connection_loss_is_terminal pinned reader_open :
  advance pinned reader_open ConnectionLost = Stop.
Proof. reflexivity. Qed.

Theorem after_gap_only_pinned_import_can_emit first id resumed :
  advance (Some first) true QueueFull = Skip resumed ->
  advance resumed true (Sample id) = Emit id -> id = first.
Proof.
  simpl. intros gap. inversion gap; subst resumed. simpl.
  destruct (Nat.eqb_spec first id); congruence.
Qed.

(* The CLI clock starts once, not once per reply. Each successful poll
   brackets the owner's observation without claiming an owner clock. *)
Definition timing (origin start received : nat) : nat * nat :=
  (received - origin, received - start).

Theorem watch_poll_within_elapsed origin start received :
  origin <= start <= received ->
  snd (timing origin start received) <= fst (timing origin start received).
Proof. unfold timing; simpl; lia. Qed.

Theorem watch_elapsed_spans_busy_gap origin first_start first_reply busy_start busy_reply next_start next_reply :
  origin <= first_start -> first_start <= first_reply ->
  first_reply <= busy_start -> busy_start <= busy_reply ->
  busy_reply <= next_start -> next_start <= next_reply ->
  fst (timing origin next_start next_reply) - fst (timing origin first_start first_reply)
    = next_reply - first_reply.
Proof. unfold timing; simpl; lia. Qed.

Print Assumptions queue_full_preserves_pin.
Print Assumptions closed_pipe_stops_during_gap.
Print Assumptions connection_loss_is_terminal.
Print Assumptions after_gap_only_pinned_import_can_emit.
Print Assumptions watch_poll_within_elapsed.
Print Assumptions watch_elapsed_spans_busy_gap.
