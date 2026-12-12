(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

(* One resource and window, in that resource's native units. Include
   carried claims in spent. The allocator enumerates all real bottlenecks. *)
Record axis := Axis {
  capacity : nat;
  foreground : nat;
  drain : nat;
  control : nat;
  spent : nat;
  step : nat;
}.

Definition protected a := foreground a + drain a + control a.
Definition fits a := protected a + spent a + step a <=? capacity a.

Definition admit seen healthy window slack running next axes :=
  seen && healthy && window && (running + next <=? slack) && forallb fits axes.

Theorem admitted_keeps_each_reserve seen healthy window slack running next axes a :
  admit seen healthy window slack running next axes = true -> In a axes ->
  protected a <= capacity a - spent a - step a.
Proof.
  unfold admit. rewrite !andb_true_iff. intros [_ H] Member.
  rewrite forallb_forall in H. specialize (H a Member).
  unfold fits in H. apply Nat.leb_le in H. lia.
Qed.

Theorem one_short_axis_refuses seen healthy window slack running next axes a :
  In a axes -> capacity a < protected a + spent a + step a ->
  admit seen healthy window slack running next axes = false.
Proof.
  intros Member Short. unfold admit.
  destruct (forallb fits axes) eqn:H; [|apply andb_false_r].
  rewrite forallb_forall in H. specialize (H a Member).
  unfold fits in H. apply Nat.leb_le in H. lia.
Qed.

Theorem excessive_blocking_refuses seen healthy window slack running next axes :
  slack < running + next -> admit seen healthy window slack running next axes = false.
Proof.
  intros Over. unfold admit. apply Nat.leb_gt in Over. rewrite Over, !andb_false_r.
  reflexivity.
Qed.

(* Supply the path's serial blocking bound as [next], not an
   independent copy of the full slack to each queue. *)
Example two_short_delays_can_exhaust_shared_slack :
  admit true true true 4 0 3 [Axis 8 2 3 1 0 2] = true /\
  admit true true true 4 0 (3 + 3) [Axis 8 2 3 1 0 2] = false.
Proof. split; reflexivity. Qed.

Theorem stale_scope_refuses healthy window slack running next axes :
  admit false healthy window slack running next axes = false.
Proof. reflexivity. Qed.

(* Admission is serialized per resource. Keep an issued step spent until
   the window closes, even if its actual I/O turns out shorter. *)
Theorem serial_debits_do_not_reuse_capacity cap reserve used x y :
  reserve + used + x <= cap ->
  reserve + (used + x) + y <= cap -> reserve + used + x + y <= cap.
Proof. lia. Qed.

(* Closing a window may discard its finished work, but not a claim still
   held by a provider. Terminal collection is checked by the custody layer. *)
Definition carry (terminal_collected : bool) (bound : nat) :=
  if terminal_collected then 0 else bound.

Theorem a_live_command_reduces_the_next_window cap reserve old new :
  reserve + carry false old + new <= cap -> reserve + old + new <= cap.
Proof. simpl. auto. Qed.

(* [verified_decision] includes the exact owner, successor and debt
   identity. A receipt, seal, or completion alone is not that decision. *)
Definition retire (verified_decision : bool) (remaining units : nat) :=
  if verified_decision && (units <=? remaining) then remaining - units else remaining.

Theorem unselected_work_cannot_reduce_durable_debt remaining units :
  retire false remaining units = remaining.
Proof. reflexivity. Qed.

Theorem debt_release_requires_exact_verified_debit verified remaining units :
  retire verified remaining units < remaining -> verified = true /\ units <= remaining.
Proof.
  unfold retire. destruct (verified && (units <=? remaining)) eqn:E.
  - rewrite andb_true_iff, Nat.leb_le in E. auto.
  - lia.
Qed.

(* Durable intake funds the whole remaining drain, not just its first
   service quantum. The capacity here is in already reserved drain units;
   volatile service estimates cannot be used to mint these units. *)
Definition accepts_debt viable cap owed added := viable && (owed + added <=? cap).

Theorem no_new_debt_during_shortfall cap owed added :
  accepts_debt false cap owed added = false /\ retire false owed added = owed.
Proof. split; reflexivity. Qed.

Theorem fresh_debt_keeps_the_drain_funded viable cap owed added :
  accepts_debt viable cap owed added = true -> owed + added <= cap.
Proof.
  unfold accepts_debt. rewrite andb_true_iff, Nat.leb_le. tauto.
Qed.

Example reverse_capacity_does_not_buy_forward_capacity :
  admit true true true 4 1 1 [Axis 7 2 3 1 0 2; Axis 80 2 3 1 0 2] = false.
Proof. reflexivity. Qed.

Example fit_in_bytes_still_refuses_a_long_step :
  admit true true true 4 1 4 [Axis 80 2 3 1 0 2] = false.
Proof. reflexivity. Qed.

Example exact_fit_admits :
  admit true true true 4 1 3 [Axis 8 2 3 1 0 2; Axis 9 2 3 1 1 2] = true.
Proof. reflexivity. Qed.

Print Assumptions admitted_keeps_each_reserve.
Print Assumptions one_short_axis_refuses.
Print Assumptions excessive_blocking_refuses.
Print Assumptions stale_scope_refuses.
Print Assumptions serial_debits_do_not_reuse_capacity.
Print Assumptions a_live_command_reduces_the_next_window.
Print Assumptions unselected_work_cannot_reduce_durable_debt.
Print Assumptions debt_release_requires_exact_verified_debit.
Print Assumptions no_new_debt_during_shortfall.
Print Assumptions fresh_debt_keeps_the_drain_funded.

(* The current serial signed replacement uses two staging seals, including
   exact restage, and a separately funded canonical publication. These are
   call-count floors, not forecasts of bytes, placement or service time. *)
Definition serial_seal_has_floor staging_barriers commit_writes commit_barriers :=
  (2 <=? staging_barriers) && (4 <=? commit_writes) && (2 <=? commit_barriers).

Theorem serial_seal_requires_each_call_floor staging writes barriers :
  serial_seal_has_floor staging writes barriers = true ->
  2 <= staging /\ 4 <= writes /\ 2 <= barriers.
Proof.
  unfold serial_seal_has_floor. rewrite !andb_true_iff, !Nat.leb_le. tauto.
Qed.

Theorem another_balance_cannot_fund_a_missing_staging_barrier writes barriers :
  serial_seal_has_floor 1 writes barriers = false.
Proof. reflexivity. Qed.

Print Assumptions serial_seal_requires_each_call_floor.
Print Assumptions another_balance_cannot_fund_a_missing_staging_barrier.

(* The first operator path does not buy tail isolation with an idle sample.
   It holds exclusive custody of an exported Pool with settled authority. *)
Definition admits_offline_move exported exclusive no_carrier no_provider settled funded :=
  exported && exclusive && no_carrier && no_provider && settled && funded.

Theorem offline_move_requires_exclusive_settled_custody
    exported exclusive no_carrier no_provider settled funded :
  admits_offline_move exported exclusive no_carrier no_provider settled funded = true ->
  exported = true /\ exclusive = true /\ no_carrier = true /\ no_provider = true /\
  settled = true /\ funded = true.
Proof. unfold admits_offline_move. now rewrite !andb_true_iff; tauto. Qed.

Inductive offline_move_result := NotSelected | Uncertain | VerifiedSealed.
Inductive offline_reply := NoSelection | ResolveBeforeRetry | SelectedReleasePending | MoveComplete.

Definition report_offline_move result (released : bool) :=
  match result with
  | NotSelected => NoSelection
  | Uncertain => ResolveBeforeRetry
  | VerifiedSealed => if released then MoveComplete else SelectedReleasePending
  end.

Theorem failed_release_reports_the_selected_move :
  report_offline_move VerifiedSealed false = SelectedReleasePending.
Proof. reflexivity. Qed.

Theorem offline_success_requires_seal_and_release result released :
  report_offline_move result released = MoveComplete ->
  result = VerifiedSealed /\ released = true.
Proof. destruct result, released; simpl; intuition discriminate. Qed.

Print Assumptions offline_move_requires_exclusive_settled_custody.
Print Assumptions failed_release_reports_the_selected_move.
Print Assumptions offline_success_requires_seal_and_release.
