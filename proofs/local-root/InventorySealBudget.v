(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* A selected exact inventory already bounds raw replay. An ordinary
   sync can repair fixed selectors but cannot stage a serial seal there.
   Serial replay keeps the existing bound on gap cost per barrier. *)
Inductive replay := Serial | Inventory.
Inductive gap (bound : nat) : replay -> nat -> Prop :=
| serial_gap n : n <= bound -> gap bound Serial n
| inventory_gap : gap bound Inventory 0.
Inductive gaps (bound : nat) (mode : replay) : nat -> nat -> Prop :=
| no_barriers : gaps bound mode 0 0
| with_barrier n spent delta :
    gaps bound mode n spent -> gap bound mode delta ->
    gaps bound mode (S n) (spent + delta).
Definition reserve mode count bound :=
  match mode with Serial => count * bound | Inventory => 0 end.
Theorem ordinary_barriers_fit_seal_budget mode count bound spent :
  gaps bound mode count spent -> spent <= reserve mode count bound.
Proof.
  intros H; induction H; [destruct mode; simpl; lia|].
  destruct H0; simpl in *; lia.
Qed.
Corollary inventory_quote_does_not_spend_record_reserve
    count bound seal records held free :
  gaps bound Inventory count seal -> records + held <= free ->
  seal + records + held <= free.
Proof.
  intros H F. apply ordinary_barriers_fit_seal_budget in H; simpl in H; lia.
Qed.

(* Serial sealing preserves the replay epoch (zero) even though a selected
   descriptor advances. Inventory retirement still uses its existing quiet
   prefix. In particular, a different inventory epoch is not a serial seal. *)
Definition record_epoch mode generation :=
  match mode with Serial => 0 | Inventory => generation end.

Theorem serial_seal_keeps_record_epoch generation :
  record_epoch Serial generation = record_epoch Serial (S generation).
Proof. reflexivity. Qed.

(* Prepared, Committed, Retire and (mirror only) handoff removal each spend
   at most one seal. The root's independent existing quote is in records. *)
Corollary bounded_retirement_with_serial_seals bound phases spent records held free :
  gaps bound Serial phases spent -> phases <= 4 ->
  records + 4 * bound + held <= free ->
  records + spent + held <= free.
Proof.
  intros H Phases Fit.
  apply ordinary_barriers_fit_seal_budget in H; simpl in H.
  nia.
Qed.
Print Assumptions serial_seal_keeps_record_epoch.
Print Assumptions bounded_retirement_with_serial_seals.

(* The next receipt authority barrier is quoted from the cursor after
   its fixed-size frame. A price for a later barrier cannot be reused
   after the cursor or the seal decision has changed. *)
Definition marker_spend (frame : nat) (successor : option nat) (cursor : nat) :=
  frame + match successor with
          | Some start => start - (cursor + frame)
          | None => 0
          end.

Theorem next_marker_tracks_append_frontier cursor frame successor free held :
  (forall start, successor = Some start -> cursor + frame <= start) ->
  marker_spend frame successor cursor + held <= free ->
  (match successor with Some start => start | None => cursor + frame end)
      + held <= cursor + free.
Proof.
  unfold marker_spend. destruct successor as [start|]; simpl; intros H Fit.
  - specialize (H start eq_refl).
    assert (cursor + frame + (start - (cursor + frame)) = start) as Exact.
    { rewrite Nat.add_comm. now apply Nat.sub_add. }
    lia.
  - lia.
Qed.

Theorem next_marker_within_serial_bound cursor frame successor bound :
  (forall start, successor = Some start -> start <= cursor + frame + bound) ->
  marker_spend frame successor cursor <= frame + bound.
Proof.
  unfold marker_spend. destruct successor as [start|]; simpl; intros H.
  - specialize (H start eq_refl). lia.
  - lia.
Qed.

Print Assumptions next_marker_tracks_append_frontier.
Print Assumptions next_marker_within_serial_bound.
