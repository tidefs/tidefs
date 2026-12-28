(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* The cold replay window remains excluded in full, even when the
   selected stop is much earlier. Workspaces and grants are exclusions,
   not assignments of new birth numbers. *)
Definition eligible (record append description pinned borrowed : bool) :=
  negb (record || append || description || pinned || borrowed).
Theorem no_overwrite r a d p b : eligible r a d p b = true ->
  r = false /\ a = false /\ d = false /\ p = false /\ b = false.
Proof. unfold eligible. rewrite negb_true_iff. repeat rewrite orb_false_iff. tauto. Qed.
Theorem held_is_excluded r a d p : eligible r a d p true = false.
Proof. unfold eligible. rewrite orb_true_r. reflexivity. Qed.
Theorem independent_gaps (price a b : nat) : price > 0 ->
  price <= a -> price <= b -> 2 <= a / price + b / price.
Proof. intros. assert (1 <= a / price) by (apply Nat.div_le_lower_bound; lia).
  assert (1 <= b / price) by (apply Nat.div_le_lower_bound; lia). lia. Qed.
Theorem joined_boundary l r price : price > 0 ->
  (l+r)/price = l/price + r/price + (l mod price + r mod price)/price.
Proof. intro H. pose proof (Nat.div_mod l price ltac:(lia)) as L.
  pose proof (Nat.div_mod r price ltac:(lia)) as R.
  replace (l+r) with ((l mod price + r mod price) + (l/price+r/price)*price) by nia.
  rewrite Nat.div_add by lia. lia. Qed.
Print Assumptions no_overwrite.
Print Assumptions held_is_excluded.
Print Assumptions independent_gaps.
Print Assumptions joined_boundary.

(* Dropping a client-side witness is not a terminal acknowledgement. *)
Definition may_return same_epoch never_sent install_terminal selecting clear :=
  same_epoch && (never_sent || install_terminal) && negb selecting && clear.

Theorem uncertain_grant_stays_masked epoch selecting clear :
  may_return epoch false false selecting clear = false.
Proof. destruct epoch; reflexivity. Qed.

Theorem stale_epoch_cannot_free_new_map unsent terminal selecting clear :
  may_return false unsent terminal selecting clear = false.
Proof. reflexivity. Qed.

Theorem selected_geometry_wins epoch unsent terminal selecting :
  may_return epoch unsent terminal selecting false = false.
Proof. unfold may_return. apply andb_false_r. Qed.

Print Assumptions uncertain_grant_stays_masked.
Print Assumptions stale_epoch_cannot_free_new_map.
Print Assumptions selected_geometry_wins.
