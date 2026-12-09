(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Bounds use one common objective. `funded` includes all affected resource
   dimensions; `allowed` is policy eligibility, not permission to serve a
   live view or select a locator. The model does not estimate either input. *)
Record evidence := Evidence {
  fresh : bool;
  allowed : bool;
  funded : bool;
  meets_objective : bool;
  benefit_floor : nat;
  cost_ceiling : nat;
}.

Definition qualifies margin e :=
  fresh e && allowed e && funded e && meets_objective e &&
  (cost_ceiling e + margin <? benefit_floor e).

Theorem qualification_requires_conservative_payback margin e :
  qualifies margin e = true ->
  fresh e = true /\ allowed e = true /\ funded e = true /\ meets_objective e = true /\
  cost_ceiling e + margin < benefit_floor e.
Proof.
  unfold qualifies. intros H. apply andb_true_iff in H as [H P].
  apply andb_true_iff in H as [H O].
  apply andb_true_iff in H as [H B]. apply andb_true_iff in H as [F A].
  apply Nat.ltb_lt in P. auto.
Qed.

Theorem conservative_bounds_imply_payback margin e actual_cost actual_benefit :
  qualifies margin e = true -> actual_cost <= cost_ceiling e ->
  benefit_floor e <= actual_benefit -> actual_cost + margin < actual_benefit.
Proof.
  intros E C B. apply qualification_requires_conservative_payback in E as [_ [_ [_ [_ P]]]].
  lia.
Qed.

(* The matching flag comes from the same predeclared demand and comparable
   starting conditions, not from equal success counts. Completion refers to
   the original offered demand in both arms. Fallback wait is included in
   the trial wait, not in the extra costs below. *)
Record trial_window := TrialWindow {
  matched_demand : bool;
  control_complete : bool;
  trial_complete : bool;
  control_wait_floor : nat;
  trial_wait_ceiling : nat;
  induced_cost_ceiling : nat;
}.

Definition earns_payback margin w :=
  matched_demand w && control_complete w && trial_complete w &&
  (trial_wait_ceiling w + induced_cost_ceiling w + margin <? control_wait_floor w).

Theorem window_needs_matched_completed_demand margin w :
  earns_payback margin w = true ->
  matched_demand w = true /\ control_complete w = true /\ trial_complete w = true.
Proof.
  unfold earns_payback. intros H. apply andb_true_iff in H as [H _].
  apply andb_true_iff in H as [H T]. apply andb_true_iff in H as [M C].
  auto.
Qed.

Theorem window_bounds_cover_total_wait_and_extra_cost margin w actual_control actual_trial extra :
  earns_payback margin w = true ->
  control_wait_floor w <= actual_control -> actual_trial <= trial_wait_ceiling w ->
  extra <= induced_cost_ceiling w -> actual_trial + extra + margin < actual_control.
Proof.
  unfold earns_payback. intros H C T E. apply andb_true_iff in H as [_ P].
  apply Nat.ltb_lt in P. lia.
Qed.

Definition add_common_wait n w :=
  TrialWindow (matched_demand w) (control_complete w) (trial_complete w)
    (control_wait_floor w + n) (trial_wait_ceiling w + n) (induced_cost_ceiling w).

Theorem matched_common_wait_does_not_change_payback margin w n :
  earns_payback margin (add_common_wait n w) = earns_payback margin w.
Proof.
  unfold earns_payback, add_common_wait; simpl.
  f_equal. apply Bool.eq_true_iff_eq. rewrite !Nat.ltb_lt. lia.
Qed.

Example a_fast_partial_trial_does_not_earn_payback :
  earns_payback 1 (TrialWindow true true false 100 1 1) = false.
Proof. reflexivity. Qed.

Example delay_on_one_file_can_outweigh_another_files_savings :
  earns_payback 1 (TrialWindow true true true (20 + 20) (5 + 35) 0) = false.
Proof. reflexivity. Qed.

(* When citing a window as evidence of a benefit, require its own payback
   check. The forecast still needs independent bounds for the future view. *)
Definition with_measured_benefit margin w e :=
  Evidence (fresh e && earns_payback margin w) (allowed e) (funded e)
    (meets_objective e) (benefit_floor e) (cost_ceiling e).

Theorem a_forecast_cannot_use_an_incomplete_window_as_positive_evidence margin w e :
  qualifies margin (with_measured_benefit margin w e) = true ->
  matched_demand w = true /\ control_complete w = true /\ trial_complete w = true.
Proof.
  intro Qualified.
  apply qualification_requires_conservative_payback in Qualified as [Fresh _].
  simpl in Fresh. apply andb_true_iff in Fresh as [_ Payback].
  now apply window_needs_matched_completed_demand in Payback.
Qed.

(* [Inadequate] means a current comparison found the cheaper choice
   insufficient or ineligible. A missing comparison is [Unknown]. *)
Inductive comparison := Unknown | Inadequate | Adequate.
Inductive proposal := Stay | RetainCopy | RequestReadGrant | ProposeMove.

(* Ranking alone is not the measured policy entrypoint below. *)
Definition rank margin origin clean nonmoving copy grant move writer_waiting :=
  match origin with
  | Unknown | Adequate => Stay
  | Inadequate =>
      match clean with
      | Adequate => if qualifies margin copy then RetainCopy else Stay
      | Unknown => Stay
      | Inadequate =>
          match nonmoving with
          | Unknown => Stay
          | Adequate =>
              if negb writer_waiting && qualifies margin grant then RequestReadGrant else Stay
          | Inadequate => if qualifies margin move then ProposeMove else Stay
          end
      end
  end.

Theorem move_requires_all_cheaper_comparisons margin o c n copy grant move waiting :
  rank margin o c n copy grant move waiting = ProposeMove ->
  o = Inadequate /\ c = Inadequate /\ n = Inadequate /\ qualifies margin move = true.
Proof.
  destruct o, c, n; simpl; intros H; try discriminate H;
    repeat match type of H with
           | context [if ?condition then _ else _] => destruct condition eqn:? in H
           end;
    try discriminate H; auto.
Qed.

Theorem adequate_clean_copy_does_not_escalate margin n copy grant move waiting :
  qualifies margin copy = true ->
  rank margin Inadequate Adequate n copy grant move waiting = RetainCopy.
Proof. simpl. now intros ->. Qed.

Theorem an_incompatible_waiter_blocks_read_grant margin o c n copy grant move :
  rank margin o c n copy grant move true <> RequestReadGrant.
Proof. destruct o, c, n; simpl; try discriminate; destruct (qualifies margin copy), (qualifies margin move); discriminate. Qed.

Example a_fast_move_cannot_replace_missing_nonmoving_evidence :
  let e := Evidence true true true true 80 7 in
  rank 2 Inadequate Inadequate Unknown e e e false = Stay.
Proof. reflexivity. Qed.

Example no_optional_work_on_a_zero_budget :
  let e := Evidence true true false true 80 7 in
  rank 2 Inadequate Inadequate Inadequate e e e false = Stay.
Proof. reflexivity. Qed.

(* Use the matched trial for each proposed action. A completed trial is
   not a forecast: the separate evidence must still be fresh, funded, and
   meet the tail-latency and service objectives. *)
Definition choose margin origin clean nonmoving copy grant move
    copy_window grant_window move_window writer_waiting :=
  if 0 <? margin then
    rank margin origin clean nonmoving
      (with_measured_benefit margin copy_window copy)
      (with_measured_benefit margin grant_window grant)
      (with_measured_benefit margin move_window move) writer_waiting
  else Stay.

Theorem move_needs_matched_payback_and_inadequate_cheaper_paths
    margin o c n copy grant move cw gw mw waiting :
  choose margin o c n copy grant move cw gw mw waiting = ProposeMove ->
  0 < margin /\ o = Inadequate /\ c = Inadequate /\ n = Inadequate /\
  earns_payback margin mw = true.
Proof.
  unfold choose. destruct (0 <? margin) eqn:Positive; [|discriminate].
  apply Nat.ltb_lt in Positive. intros Selected.
  apply move_requires_all_cheaper_comparisons in Selected as [O [C [N E]]].
  apply qualification_requires_conservative_payback in E as [Fresh _].
  cbn in Fresh. apply andb_true_iff in Fresh as [_ Payback]. auto.
Qed.

Theorem incomplete_trial_cannot_propose_a_move margin o c n copy grant move cw gw mw waiting :
  trial_complete mw = false ->
  choose margin o c n copy grant move cw gw mw waiting <> ProposeMove.
Proof.
  intros Incomplete Proposed.
  apply move_needs_matched_payback_and_inadequate_cheaper_paths in Proposed as [_ [_ [_ [_ Payback]]]].
  apply window_needs_matched_completed_demand in Payback as [_ [_ Complete]]. congruence.
Qed.

Example fewer_origin_reads_do_not_override_a_failed_tail_objective :
  let candidate := Evidence true true true false 80 7 in
  let win := TrialWindow true true true 100 20 7 in
  choose 2 Inadequate Inadequate Inadequate candidate candidate candidate win win win false = Stay.
Proof. reflexivity. Qed.
