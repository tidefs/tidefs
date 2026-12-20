(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Model one observation after exact-Pool discovery. The native connection
   supplies the event. The manifest can pin an import before the first
   poll; without a manifest ID, only a validated sample can set the pin. *)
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

Theorem discovery_rejects_replacement_before_first_sample first replacement gap pin :
  first <> replacement ->
  (gap = QueueFull \/ gap = OwnerBusy) ->
  advance (Some first) true gap = Skip pin ->
  advance pin true (Sample replacement) = Stop.
Proof.
  intros Different [-> | ->] Skipped; inversion Skipped; subst pin;
    simpl; destruct (Nat.eqb_spec first replacement); congruence.
Qed.

Theorem legacy_manifest_pins_first_sample id : advance None true (Sample id) = Emit id.
Proof. reflexivity. Qed.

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

(* Count only polls that advance chose to skip. Match the CLI's finite
   counters by saturating at a bound, without changing the import pin. *)
Definition skip_counts (bound : nat) (counts : nat * nat)
    (event : Observation) (result : Step) : nat * nat :=
  match event, result with
  | OwnerBusy, Skip _ => (Nat.min bound (S (fst counts)), snd counts)
  | QueueFull, Skip _ => (fst counts, Nat.min bound (S (snd counts)))
  | _, _ => counts
  end.

Theorem watch_counts_only_matching_skips bound pinned reader_open event counts :
  skip_counts bound counts event (advance pinned reader_open event) =
  match reader_open, event with
  | true, OwnerBusy => (Nat.min bound (S (fst counts)), snd counts)
  | true, QueueFull => (fst counts, Nat.min bound (S (snd counts)))
  | _, _ => counts
  end.
Proof. destruct reader_open, event; reflexivity. Qed.

Theorem watch_emission_keeps_counts bound pinned reader_open event counts id :
  advance pinned reader_open event = Emit id ->
  skip_counts bound counts event (advance pinned reader_open event) = counts.
Proof. intro emitted. rewrite emitted. destruct event; reflexivity. Qed.

Print Assumptions queue_full_preserves_pin.
Print Assumptions closed_pipe_stops_during_gap.
Print Assumptions connection_loss_is_terminal.
Print Assumptions after_gap_only_pinned_import_can_emit.
Print Assumptions discovery_rejects_replacement_before_first_sample.
Print Assumptions legacy_manifest_pins_first_sample.
Print Assumptions watch_poll_within_elapsed.
Print Assumptions watch_elapsed_spans_busy_gap.
Print Assumptions watch_counts_only_matching_skips.
Print Assumptions watch_emission_keeps_counts.

(* The wakeup carries no owner sample. A shutdown reported by stdout
   ends the idle wait; a signal interruption just reuses its deadline. *)
Inductive WaitWake := OutputClosed | Interrupted | Deadline.
Inductive WaitStep := EndWatch | WaitAgain (remaining : nat) | PollOwner.

Definition after_wait (deadline now : nat) (wake : WaitWake) : WaitStep :=
  match wake with
  | OutputClosed => EndWatch
  | Interrupted | Deadline =>
      if now <? deadline then WaitAgain (deadline - now) else PollOwner
  end.

Theorem no_owner_poll_after_idle_output_close deadline now :
  after_wait deadline now OutputClosed = EndWatch.
Proof. reflexivity. Qed.

Theorem idle_interrupt_keeps_deadline deadline now :
  now < deadline -> after_wait deadline now Interrupted = WaitAgain (deadline - now).
Proof. intros H. unfold after_wait. now apply Nat.ltb_lt in H; rewrite H. Qed.

Theorem idle_timeout_permits_next_poll deadline now :
  deadline <= now -> after_wait deadline now Deadline = PollOwner.
Proof. intros H. unfold after_wait. now apply Nat.ltb_ge in H; rewrite H. Qed.
