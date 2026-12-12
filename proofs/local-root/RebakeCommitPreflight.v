(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One optional subprotocol on the raw singleton: the quote identity binds
   the Pool owner, exact selected receipt, staged successor, member frontier,
   and all cost-relevant pending state. Equality abstracts a live exact
   comparison, not a check of the selected root generation alone. *)
Record work := {
  read_calls : nat;
  read_bytes : nat;
  write_calls : nat;
  write_bytes : nat;
  barriers : nat
}.

Definition fits w b :=
  (read_calls w <=? read_calls b) && (read_bytes w <=? read_bytes b) &&
  (write_calls w <=? write_calls b) && (write_bytes w <=? write_bytes b) &&
  (barriers w <=? barriers b).

Definition zero := {| read_calls := 0; read_bytes := 0; write_calls := 0;
                      write_bytes := 0; barriers := 0 |}.

Definition debit b w :=
  {| read_calls := read_calls b - read_calls w;
     read_bytes := read_bytes b - read_bytes w;
     write_calls := write_calls b - write_calls w;
     write_bytes := write_bytes b - write_bytes w;
     barriers := barriers b - barriers w |}.

Record quote := { bound_to : nat; append_bytes : nat; device_work : work }.

Record live := {
  authority : nat;
  converged : bool;
  selector_idle : bool;
  next_generation : nat;
  generation_limit : nat;
  reserved_through : nat;
  append_free : nat;
  protected_append : nat;
  optional_work : work
}.

(* Check that the already reserved ceiling covers the next receipt
   generation. Foreground/recovery work has already been excluded from
   [optional_work]. Do not extend the receipt ceiling here. *)
Definition preflight s q :=
  (bound_to q =? authority s) && converged s && selector_idle s &&
  (0 <? next_generation s) && (next_generation s <? generation_limit s) &&
  (next_generation s <=? reserved_through s) &&
  (append_bytes q + protected_append s <=? append_free s) &&
  fits (device_work q) (optional_work s).

(* The owner must bind that generation and its selector slot to the
   debited credit before handing off any I/O. This function models only
   the credit decision, not that ownership transfer or device effects. *)
Definition reserve s q : option (nat * work) :=
  if preflight s q then
    Some (append_free s - append_bytes q, debit (optional_work s) (device_work q))
  else None.

Theorem stale_quote_refused s q :
  bound_to q <> authority s -> reserve s q = None.
Proof. intro H. unfold reserve, preflight. now rewrite (proj2 (Nat.eqb_neq _ _) H). Qed.

Theorem rollover_refused s q :
  reserved_through s < next_generation s -> reserve s q = None.
Proof.
  intro H. unfold reserve, preflight. rewrite (proj2 (Nat.leb_gt _ _) H).
  now repeat rewrite andb_false_r.
Qed.

Theorem not_enough_device_credit s q :
  fits (device_work q) (optional_work s) = false -> reserve s q = None.
Proof. intro H. unfold reserve, preflight. now rewrite H, andb_false_r. Qed.

Theorem reservation_requires_live_selector s q grant :
  reserve s q = Some grant ->
  bound_to q = authority s /\ converged s = true /\ selector_idle s = true /\
  0 < next_generation s < generation_limit s /\
  next_generation s <= reserved_through s.
Proof.
  unfold reserve. destruct (preflight s q) eqn:Admitted; [|discriminate].
  intros _. unfold preflight in Admitted.
  repeat rewrite andb_true_iff in Admitted.
  destruct Admitted as [[[[[[[Authority Converged] Idle] Positive] Limit] Ceiling] Space] Work].
  apply Nat.eqb_eq in Authority. apply Nat.ltb_lt in Positive, Limit.
  apply Nat.leb_le in Ceiling. repeat split; assumption.
Qed.

Theorem reservation_preserves_protected_credit s q free remaining :
  reserve s q = Some (free, remaining) ->
  protected_append s <= free /\
  fits (device_work q) (optional_work s) = true /\
  remaining = debit (optional_work s) (device_work q).
Proof.
  unfold reserve. destruct (preflight s q) eqn:Admitted; [|discriminate].
  intros E. inversion E; subst; clear E. unfold preflight in Admitted.
  apply andb_true_iff in Admitted as [Prefix Work].
  apply andb_true_iff in Prefix as [_ Space]. apply Nat.leb_le in Space.
  split; [lia|auto].
Qed.

(* The terminator can spend no append capacity yet still require work.
   Counts describe one minimal illustrative envelope, not a full quote
   for the canonical publisher. *)
Definition tail_work :=
  {| read_calls := 1; read_bytes := 96; write_calls := 1; write_bytes := 96;
     barriers := 1 |}.

Definition fixture w :=
  {| authority := 1; converged := true; selector_idle := true;
     next_generation := 7; generation_limit := 10; reserved_through := 7;
     append_free := 200; protected_append := 200; optional_work := w |}.

Definition tail_only := {| bound_to := 1; append_bytes := 0; device_work := tail_work |}.

Example exact_tail_work_reserves_without_spending_append_bytes :
  reserve (fixture tail_work) tail_only = Some (200, zero).
Proof. reflexivity. Qed.

Example one_write_byte_short_refuses_even_though_append_fits :
  reserve (fixture {| read_calls := 1; read_bytes := 96;
                      write_calls := 1; write_bytes := 95; barriers := 1 |}) tail_only = None.
Proof. reflexivity. Qed.

Example missing_barrier_refuses_even_though_device_bytes_fit :
  reserve (fixture {| read_calls := 1; read_bytes := 96;
                      write_calls := 1; write_bytes := 96; barriers := 0 |}) tail_only = None.
Proof. reflexivity. Qed.

Print Assumptions stale_quote_refused.
Print Assumptions rollover_refused.

(* A cold reservation is a separate append. A successful marker changes
   the ceiling, not the next generation or the selected root. An issued
   but unverified marker grants no later mutation until reopen. *)
Definition cold_marker_fits room marker planned protected :=
  marker + planned + protected <=? room.

Definition cold_marker_result issued verified (root next old_ceiling last : nat) :=
  (root, next, if issued && verified then last else old_ceiling,
   negb issued || verified).

Theorem cold_marker_leaves_room room marker planned protected :
  cold_marker_fits room marker planned protected = true ->
  planned + protected <= room - marker.
Proof. unfold cold_marker_fits. rewrite Nat.leb_le. lia. Qed.

Theorem cold_marker_preserves_selection root next old last :
  cold_marker_result true true root next old last = (root, next, last, true).
Proof. reflexivity. Qed.

Theorem unverified_cold_marker_fences root next old last :
  cold_marker_result true false root next old last = (root, next, old, false).
Proof. reflexivity. Qed.

Print Assumptions cold_marker_leaves_room.
Print Assumptions cold_marker_preserves_selection.
Print Assumptions unverified_cold_marker_fences.

(* The quote assumes both leaves and every successor object are new.
   Reused records can reduce consumption, never the final receipt. *)
Theorem cold_move_quote_includes_final_receipt successor leaf_used successor_used :
  leaf_used <= 2 -> successor_used <= successor ->
  leaf_used + successor_used + 1 <= 2 + successor + 1.
Proof. lia. Qed.

Print Assumptions cold_move_quote_includes_final_receipt.
Print Assumptions not_enough_device_credit.
Print Assumptions reservation_requires_live_selector.
Print Assumptions reservation_preserves_protected_credit.

(* Replacing an existing typed dataset row changes only fixed-width fields.
   Other sections (including the schema version) are unchanged; the member
   frontier rows can carry new values but have a fixed width. *)
Definition rebake_root_size fixed dataset_rows member_rows :=
  fixed + dataset_rows * (16 + 1 + 8 + 32 + 32 + 8) + member_rows * (16 + 8).

Theorem same_shape_reuses_root_size fixed before other previous_members live_members :
  before = S other -> previous_members = live_members ->
  rebake_root_size fixed before previous_members =
  rebake_root_size fixed (S other) live_members.
Proof. now intros -> ->. Qed.

Print Assumptions same_shape_reuses_root_size.

(* Pool Runtime uses this quote for both kinds of single-row replacement.
   All sections outside these two fixed-width row groups are unchanged.
   First publication of a row or a changed frontier count must re-encode. *)
Definition dataset_root_replacement_size fixed old_rows new_rows old_members new_members :=
  if (old_rows =? new_rows) && (old_members =? new_members) then
    rebake_root_size fixed old_rows old_members
  else rebake_root_size fixed new_rows new_members.

Theorem dataset_root_replacement_quote_exact fixed old_rows new_rows old_members new_members :
  dataset_root_replacement_size fixed old_rows new_rows old_members new_members =
  rebake_root_size fixed new_rows new_members.
Proof.
  unfold dataset_root_replacement_size.
  destruct (old_rows =? new_rows) eqn:Rows; destruct (old_members =? new_members) eqn:Members;
    try reflexivity.
  now apply Nat.eqb_eq in Rows, Members; subst.
Qed.

Print Assumptions dataset_root_replacement_quote_exact.

(* The first strict receipt observation and read-only placement planning
   share one owner. A later observation still gates physical preparation. *)
Section PredecessorPlanning.
  Context {Receipt : Type}.
  Variable equal : Receipt -> Receipt -> bool.
  Definition plan_predecessor expected observed :=
    if equal observed expected then Some observed else None.
  Definition may_prepare planned live :=
    match planned with Some receipt => equal live receipt | None => false end.

  Theorem planning_reuse_does_not_replace_prepare_check expected observed live :
    equal live observed = false ->
    may_prepare (plan_predecessor expected observed) live = false.
  Proof. intros Different. unfold plan_predecessor, may_prepare.
    now destruct (equal observed expected).
  Qed.
End PredecessorPlanning.

Print Assumptions planning_reuse_does_not_replace_prepare_check.

(* The owner does not replenish the ceiling during optional selection.
   Foreground allocation uses a separate path. A false gate leaves the
   caller's final-read reserve (modeled here as one scalar) unchanged. *)
Definition serial_receipt_fits next limit ceiling :=
  (0 <? next) && (next <? limit) && (next <=? ceiling).

Definition admit_serial_receipt next limit ceiling (final_reserve : nat) :=
  ((if serial_receipt_fits next limit ceiling then Some next else None), final_reserve).

Theorem serial_receipt_gate_never_reserves_a_new_window next limit ceiling credit :
  ceiling < next -> admit_serial_receipt next limit ceiling credit = (None, credit).
Proof.
  intro Rollover. unfold admit_serial_receipt, serial_receipt_fits.
  now rewrite (proj2 (Nat.leb_gt _ _) Rollover), andb_false_r.
Qed.

Theorem serial_receipt_gate_admits_at_inclusive_ceiling next limit credit :
  0 < next < limit -> admit_serial_receipt next limit next credit = (Some next, credit).
Proof.
  intros [Positive Room]. unfold admit_serial_receipt, serial_receipt_fits.
  now rewrite (proj2 (Nat.ltb_lt _ _) Positive), (proj2 (Nat.ltb_lt _ _) Room), Nat.leb_refl.
Qed.

Print Assumptions serial_receipt_gate_never_reserves_a_new_window.
Print Assumptions serial_receipt_gate_admits_at_inclusive_ceiling.

(* The first authority observation admits three indexed frames, never a
   history search. The marker must pass before reading either predecessor
   frame, and the selector-named receipt must pass before reading payload. *)
Definition serial_authority_reads (admitted marker_ok receipt_ok : bool) :=
  if admitted then 1 + (if marker_ok then 2 + (if receipt_ok then 2 else 0) else 0) else 0.

Theorem serial_authority_observation_is_bounded admitted marker_ok receipt_ok :
  serial_authority_reads admitted marker_ok receipt_ok <= 5.
Proof. destruct admitted, marker_ok, receipt_ok; simpl; lia. Qed.

Theorem serial_authority_bad_marker_reads_no_predecessor receipt_ok :
  serial_authority_reads true false receipt_ok = 1.
Proof. reflexivity. Qed.

Print Assumptions serial_authority_observation_is_bounded.
Print Assumptions serial_authority_bad_marker_reads_no_predecessor.

(* One quiet owner-local attempt: ten selector reads (3+1+3+3),
   one prefix write including its tail, tail verification across the prepare
   barrier, and one activation barrier. Authority frames are priced separately. *)
Definition quiet_commit frames calls prefix header slot :=
  {| read_calls := calls + 12; read_bytes := frames + 2 * header + 10 * slot;
     write_calls := 4; write_bytes := prefix + 3 * slot; barriers := 2 |}.

Example quiet_commit_requires_both_barriers frames calls prefix header slot :
  fits (quiet_commit frames calls prefix header slot)
       {| read_calls := calls + 12; read_bytes := frames + 2 * header + 10 * slot;
          write_calls := 4; write_bytes := prefix + 3 * slot; barriers := 1 |} = false.
Proof. unfold fits, quiet_commit; cbn. repeat rewrite Nat.leb_refl. reflexivity. Qed.

Print Assumptions quiet_commit_requires_both_barriers.

(* Signed selection keeps two ledgers. Test the final read on a copy;
   take the commit grant under the owner before running that read. A
   refusal leaves both balances alone. Once issue starts, neither a bad
   read nor a later publication failure returns either reservation. *)
Definition reserve_signed final_bound final_available s q :=
  if fits final_bound final_available then
    match reserve s q with
    | Some (free, commit_left) => Some (debit final_available final_bound, free, commit_left)
    | None => None
    end
  else None.

Theorem signed_read_requires_both_grants final_bound final_available s q final_left free commit_left :
  reserve_signed final_bound final_available s q = Some (final_left, free, commit_left) ->
  fits final_bound final_available = true /\ final_left = debit final_available final_bound /\
  reserve s q = Some (free, commit_left).
Proof.
  unfold reserve_signed. destruct (fits final_bound final_available) eqn:F; [|discriminate].
  destruct (reserve s q) as [[remaining left]|] eqn:C; [|discriminate].
  intro H. inversion H; subst. auto.
Qed.

Print Assumptions signed_read_requires_both_grants.

(* Staging counts only records left absent after exact reuse. The owner
   checks every generation in the consecutive run and the proposed end of
   the same append span before issuing any new records. *)
Definition fresh_stage admitted_span next count through :=
  admitted_span && (0 <? next) && (0 <? count) && (next + count - 1 <=? through).

Theorem fresh_stage_stays_within_existing_authority span next count through :
  fresh_stage span next count through = true ->
  span = true /\ (forall index, index < count -> next + index <= through).
Proof.
  unfold fresh_stage. rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le.
  intros [[[Span Pos] Count] Limit]. split; [exact Span | lia].
Qed.

Print Assumptions fresh_stage_stays_within_existing_authority.
