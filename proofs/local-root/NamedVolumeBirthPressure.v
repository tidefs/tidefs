(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* A settled complete roster under its Pool owner. A birth count is
   the larger of the root and receipt histories. Byte pressure is separate.
   A hint does not authorize an omission, or even guarantee staging space. *)
Definition due limit lead retry epoch births (last : option (nat * nat)) :=
  (limit - lead <=? births) && (births <=? limit) &&
  match last with
  | None => true
  | Some (older, counted) => negb (epoch =? older) || (counted + retry <=? births)
  end.

Theorem due_within_scan_limit limit lead retry epoch births last :
  due limit lead retry epoch births last = true -> births <= limit.
Proof.
  unfold due. rewrite !andb_true_iff. intros [[_ H] _]. now apply Nat.leb_le.
Qed.

Theorem early_turn_before_cap limit lead retry epoch births :
  limit - lead <= births <= limit -> due limit lead retry epoch births None = true.
Proof.
  intros [L R]. unfold due. rewrite !andb_true_iff, !Nat.leb_le. tauto.
Qed.

Theorem no_same_epoch_retry_without_progress limit lead retry epoch last births :
  births < last + retry -> due limit lead retry epoch births (Some (epoch, last)) = false.
Proof.
  intro H. unfold due. rewrite Nat.eqb_refl. cbn.
  apply Nat.leb_gt in H. now rewrite H, andb_false_r.
Qed.

(* The existing scanner and planner supply complete ancestry, exact
   reachability (including the current root, retained snapshots and live
   pins), and funded predecessor-disjoint staging. They are not inferred
   from the count. The selector still owns the durable transition. *)
Definition surviving (selected : bool) (old kept : list nat) :=
  if selected then kept else old.

Theorem hint_does_not_authorize_reuse (complete funded published : bool) old kept live :
  (forall x, In x live -> In x old) ->
  (forall x, In x live -> In x kept) ->
  forall x, In x live -> In x (surviving (complete && funded && published) old kept).
Proof. unfold surviving. intros O K x L. destruct (complete && funded && published); auto. Qed.

Theorem before_selection_preserves_predecessor complete funded old kept :
  surviving (complete && funded && false) old kept = old.
Proof. now rewrite andb_false_r. Qed.

Print Assumptions due_within_scan_limit.
Print Assumptions early_turn_before_cap.
Print Assumptions no_same_epoch_retry_without_progress.
Print Assumptions hint_does_not_authorize_reuse.
Print Assumptions before_selection_preserves_predecessor.

(* For a complete mirror, the same history budget covers the longer
   of either member's root or receipt histories. The existing mirror
   planner must fund both members before starting an early install. *)
Definition pair_births root_a receipt_a root_b receipt_b :=
  Nat.max (Nat.max root_a receipt_a) (Nat.max root_b receipt_b).

Theorem mirror_hint_keeps_both_histories_bounded limit lead retry epoch a b c d last :
  due limit lead retry epoch (pair_births a b c d) last = true ->
  a <= limit /\ b <= limit /\ c <= limit /\ d <= limit.
Proof.
  intro H. apply due_within_scan_limit in H.
  unfold pair_births in H. now rewrite !Nat.max_lub_iff in H.
Qed.

Theorem mirror_missing_either_plan_preserves_both_predecessors
    (a b first second : bool) (old_a old_b kept_a kept_b : list nat) :
  (a = false \/ b = false) ->
  surviving (a && b && first) old_a kept_a = old_a /\
  surviving (a && b && second) old_b kept_b = old_b.
Proof.
  intros [A | B]; subst; cbn [andb surviving]; try rewrite andb_false_r; auto.
Qed.

Print Assumptions mirror_hint_keeps_both_histories_bounded.
Print Assumptions mirror_missing_either_plan_preserves_both_predecessors.

(* Only the mounted named-write entry adds an early singleton turn.
   Filesystem quiescence is checked by the existing maintenance entry;
   Store/roster readiness precedes the count. The hint is not authority. *)
Definition mounted_singleton_turn named_write ready claims_empty grants_empty quiescent pressure :=
  named_write && ready && claims_empty && grants_empty && quiescent && pressure.

Theorem mounted_singleton_requires_named_settled_admission named_write ready claims_empty grants_empty quiescent pressure :
  mounted_singleton_turn named_write ready claims_empty grants_empty quiescent pressure = true ->
  named_write = true /\ ready = true /\ claims_empty = true /\ grants_empty = true /\ quiescent = true.
Proof. unfold mounted_singleton_turn. rewrite !andb_true_iff. tauto. Qed.

Theorem mounted_singleton_enters_the_existing_scan_window limit lead retry epoch births last :
  mounted_singleton_turn true true true true true (due limit lead retry epoch births last) = true ->
  births <= limit.
Proof. cbn [mounted_singleton_turn]. apply due_within_scan_limit. Qed.

Print Assumptions mounted_singleton_requires_named_settled_admission.
Print Assumptions mounted_singleton_enters_the_existing_scan_window.

(* The exclusive writable opener can examine an otherwise over-cap bounded
   history. This does not relax the mounted bound or authorize a partial scan. *)
Definition reopen_overflow writable exclusive local_named grant roots receipts mounted reopen :=
  writable && exclusive && local_named && grant &&
  (mounted <? Nat.max roots receipts) && (Nat.max roots receipts <=? reopen).

Theorem reopen_overflow_covers_both_histories writable exclusive local_named grant roots receipts mounted reopen :
  reopen_overflow writable exclusive local_named grant roots receipts mounted reopen = true ->
  mounted < Nat.max roots receipts /\ roots <= reopen /\ receipts <= reopen.
Proof.
  unfold reopen_overflow. rewrite !andb_true_iff, Nat.ltb_lt, Nat.leb_le.
  intros [[_ H] B]. split; [exact H|now apply Nat.max_lub_iff].
Qed.

Theorem no_readonly_reopen_overflow exclusive local_named grant roots receipts mounted reopen :
  reopen_overflow false exclusive local_named grant roots receipts mounted reopen = false.
Proof. reflexivity. Qed.

(* A preexisting, funded append promise survives the ordinary online
   checkpoint's nonshrinking window test and the unchanged Data reserve.
   Stop framing is subtracted on both sides, not made writable. *)
Theorem reopen_nongrowing_charge_preserves_floor old_width new_width stop reserve held :
  old_width <= new_width -> held <= old_width - stop - reserve ->
  held <= new_width - stop - reserve.
Proof. lia. Qed.

Print Assumptions reopen_overflow_covers_both_histories.
Print Assumptions no_readonly_reopen_overflow.
Print Assumptions reopen_nongrowing_charge_preserves_floor.

(* Reopen can make two independent checked selections: retire the named
   history, then repack the retained records. A deferred repack leaves the
   first selected layout alone. Both preserve the old backed promise. *)
Theorem reopen_retirement_then_repack_preserves_floor old retired repacked stop reserve held repack_selected :
  old <= retired ->
  (repack_selected = true -> retired <= repacked) ->
  held <= old - stop - reserve ->
  held <= (if repack_selected then repacked else retired) - stop - reserve.
Proof. destruct repack_selected; simpl; intros A B C; [specialize (B eq_refl)|]; lia. Qed.

Print Assumptions reopen_retirement_then_repack_preserves_floor.

(* The member's scan hint and exact-attempt gate share the proved member
   demand. All other eligibility checks must still hold. A short grant may
   need retirement even while raw credit exceeds the generic byte hint. *)
Definition exact_request_scan ready bounded credit ordinary_hint member_demand :=
  ready && bounded && (credit <=? Nat.max ordinary_hint member_demand).

Theorem short_member_claim_reaches_the_same_bounded_scan credit ordinary_hint member_demand :
  credit < member_demand ->
  exact_request_scan true true credit ordinary_hint member_demand = true.
Proof. unfold exact_request_scan. cbn. intros H. apply Nat.leb_le. lia. Qed.

Theorem exact_request_scan_requires_existing_guards ready bounded credit ordinary_hint member_demand :
  exact_request_scan ready bounded credit ordinary_hint member_demand = true ->
  ready = true /\ bounded = true.
Proof. unfold exact_request_scan. rewrite !andb_true_iff. tauto. Qed.

Print Assumptions short_member_claim_reaches_the_same_bounded_scan.
Print Assumptions exact_request_scan_requires_existing_guards.
