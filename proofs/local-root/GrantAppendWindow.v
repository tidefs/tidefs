(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Lia.

(* Width is the verified contiguous successor, not aggregate free space.
   The member's stop, recovery reserve and receipt costs are unavailable. *)
Definition payable (width stop reserve receipts demand : nat) :=
  stop + reserve + receipts + demand <= width.

Theorem grant_write_keeps_recovery_space width stop reserve receipts demand :
  payable width stop reserve receipts demand ->
  stop + reserve <= width - receipts - demand.
Proof. unfold payable; lia. Qed.

Theorem unselected_window_is_not_credit current proposed stop reserve receipts demand :
  ~ payable current stop reserve receipts demand ->
  payable proposed stop reserve receipts demand ->
  current < proposed.
Proof. unfold payable; lia. Qed.

(* The survivor may pay the existing bounded copy cost to retire a verified
   rebuild history when a direct inventory would shrink its append window.
   This is a placement objective, never admission credit. The normal stop,
   reserve, and receipt charges still apply after selecting the new window. *)
Definition rebuild_floor (retired : bool) direct current :=
  if andb retired (Nat.ltb direct current) then Some (S current) else None.

Theorem rebuild_copy_requires_retirement retired direct current floor :
  rebuild_floor retired direct current = Some floor ->
  retired = true /\ direct < current /\ floor = S current.
Proof.
  unfold rebuild_floor. destruct retired; simpl; [|discriminate].
  destruct (direct <? current) eqn:E; [|discriminate].
  apply Nat.ltb_lt in E. intros H. inversion H. auto.
Qed.

Theorem rebuild_growth_preserves_payable_window retired direct current floor next
    stop reserve receipts demand :
  rebuild_floor retired direct current = Some floor -> floor <= next ->
  payable current stop reserve receipts demand ->
  current < next /\ payable next stop reserve receipts demand.
Proof.
  intro H. apply rebuild_copy_requires_retirement in H.
  unfold payable. lia.
Qed.
Print Assumptions rebuild_copy_requires_retirement.
Print Assumptions rebuild_growth_preserves_payable_window.

(* After the Store has checked pins and exact slot histories, a live
   candidate has one receipt or an authenticated survivor history. A
   witness on its own (for example during replay) is not retirement. *)
Definition mirror_retirement (live survivor witnessed : bool) :=
  andb live (orb survivor witnessed).

Theorem mirror_growth_needs_a_live_pair live survivor witnessed direct current floor :
  rebuild_floor (mirror_retirement live survivor witnessed) direct current = Some floor ->
  live = true /\ (survivor = true \/ witnessed = true) /\ direct < current /\ floor = S current.
Proof.
  intro H. apply rebuild_copy_requires_retirement in H.
  destruct live, survivor, witnessed; simpl in H; intuition discriminate.
Qed.

Theorem current_pair_restores_payable_window direct current next stop reserve receipts demand :
  direct < current -> S current <= next -> payable current stop reserve receipts demand ->
  rebuild_floor (mirror_retirement true false true) direct current = Some (S current) /\
  current < next /\ payable next stop reserve receipts demand.
Proof.
  intros Hdirect Hnext Hpay.
  assert (Hfloor : rebuild_floor (mirror_retirement true false true) direct current = Some (S current)).
  { unfold rebuild_floor. rewrite (proj2 (Nat.ltb_lt direct current) Hdirect). reflexivity. }
  split; [exact Hfloor|]. eapply rebuild_growth_preserves_payable_window; eassumption.
Qed.
Print Assumptions mirror_growth_needs_a_live_pair.
Print Assumptions current_pair_restores_payable_window.

(* The refused volume plan supplies its full append claim, not the user
   byte count or the gap reported by statfs. Selection changes the raw
   window, not the filesystem promise or the private volume writer. *)
Definition mounted_refill_demand grant conversion claim := grant + conversion + claim.
Definition mounted_retry_window (selected : bool) (before after : nat) := if selected then after else before.

Theorem mounted_refill_preserves_grant_and_reserve width stop reserve receipts grant conversion claim :
  payable width stop reserve receipts (mounted_refill_demand grant conversion claim) ->
  stop + reserve + grant + conversion <= width - receipts - claim.
Proof. unfold payable, mounted_refill_demand. lia. Qed.

Theorem mounted_refill_no_credit_before_selection before after stop reserve receipts grant conversion claim :
  ~ payable before stop reserve receipts (mounted_refill_demand grant conversion claim) ->
  ~ payable (mounted_retry_window false before after) stop reserve receipts
      (mounted_refill_demand grant conversion claim).
Proof. exact (fun H => H). Qed.

Theorem mounted_refill_selection_requires_larger_window before after stop reserve receipts grant conversion claim :
  ~ payable before stop reserve receipts (mounted_refill_demand grant conversion claim) ->
  payable (mounted_retry_window true before after) stop reserve receipts
      (mounted_refill_demand grant conversion claim) -> before < after.
Proof. apply unselected_window_is_not_credit. Qed.

Print Assumptions mounted_refill_preserves_grant_and_reserve.
Print Assumptions mounted_refill_no_credit_before_selection.
Print Assumptions mounted_refill_selection_requires_larger_window.

(* The full named-retirement scan is still required when a refused write
   supplies a demand. A selected file-only window can improve geometry,
   but cannot spend any of the predecessor's separate nomination history. *)
Definition spend_named_history scanned complete selected :=
  andb scanned (andb complete selected).

Theorem mounted_refill_demand_cannot_spend_partial_history scanned selected :
  spend_named_history scanned false selected = false.
Proof. destruct scanned; reflexivity. Qed.

Theorem mounted_refill_spends_history_only_with_selection scanned complete selected :
  spend_named_history scanned complete selected = true ->
  scanned = true /\ complete = true /\ selected = true.
Proof. unfold spend_named_history. now destruct scanned, complete, selected. Qed.

Print Assumptions mounted_refill_demand_cannot_spend_partial_history.
Print Assumptions mounted_refill_spends_history_only_with_selection.
