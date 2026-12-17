(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Lia.

(* One settled append window. [floor] prices the predecessor and the
   independent promises. [work] prices the entire earlier accepted batch and
   its checkpoint. [retry] is a budget still available after any prefix. *)
Definition funded (credit floor work retry : nat) :=
  floor + work + retry <= credit.

Theorem grant_survives_staging credit floor work retry prefix :
  funded credit floor work retry -> prefix <= work ->
  floor + retry + (work - prefix) <= credit - prefix.
Proof. unfold funded; lia. Qed.

Theorem close_before_admission credit floor work retry incoming next_floor :
  funded credit floor work retry -> next_floor <= floor ->
  ~ funded credit floor (work + incoming) retry ->
  floor + retry <= credit - work /\ next_floor + retry <= credit - work.
Proof. unfold funded; lia. Qed.

(* Waiting for an unacknowledged extension is not safe once its staging
   crosses the predecessor floor, even when the new root would fit. *)
Theorem final_root_alone_is_insufficient credit floor staged next_floor :
  staged + next_floor <= credit -> credit < staged + floor ->
  next_floor <= credit - staged /\ credit - staged < floor.
Proof. lia. Qed.

(* Price the initial conversion and every extension against the selected
   predecessor, not the live projection which has already debited the grant.
   [body] bounds staged work; [closure] bounds the selecting append. An
   inventory-only move may provide a larger observed credit, never a new
   file grant. Units exclude the Pool recovery reserve. *)
Definition conversion_fits credit peers old_grant body closure :=
  peers + old_grant + body + closure <= credit.

Theorem conversion_stage_keeps_pending_selection credit peers old_grant body closure staged :
  conversion_fits credit peers old_grant body closure -> staged <= body ->
  peers + old_grant + (body - staged) + closure <= credit - staged.
Proof. unfold conversion_fits; lia. Qed.

Theorem conversion_refusal_needs_no_speculative_capacity credit proposed peers old_grant body closure :
  ~ conversion_fits credit peers old_grant body closure ->
  conversion_fits proposed peers old_grant body closure -> credit < proposed.
Proof. unfold conversion_fits; lia. Qed.

Theorem settled_batch_releases_only_selected_backing credit peers old_grant new_grant body closure :
  new_grant <= old_grant -> conversion_fits credit peers old_grant body closure ->
  peers + new_grant + (old_grant - new_grant) <= credit - (body + closure).
Proof. unfold conversion_fits; lia. Qed.

Print Assumptions conversion_stage_keeps_pending_selection.
Print Assumptions conversion_refusal_needs_no_speculative_capacity.
Print Assumptions settled_batch_releases_only_selected_backing.

(* One shared window is held over two consecutive publications. The
   independent write has to fund its own selecting work outside that
   window. The converting successor may use all of the window, but only
   selected reduction can replenish it at the next turn. *)
Theorem independent_then_conversion credit backing window independent body closure :
  backing + window + independent <= credit -> body + closure <= window ->
  conversion_fits (credit - independent) 0 backing body closure.
Proof. unfold conversion_fits; lia. Qed.

Theorem conversion_window_can_recur credit grant released window spent :
  released <= grant -> grant + window <= credit -> spent <= released ->
  (grant - released) + window <= credit - spent.
Proof. lia. Qed.

Print Assumptions independent_then_conversion.
Print Assumptions conversion_window_can_recur.
