(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.

(* Split only after one insertion into a full node. Keeping contiguous
   slices preserves both all entries and their order. *)
Theorem split_full_node {A} half (rows : list A) :
  0 < half -> length rows = 2 * half + 1 ->
  let left := firstn half rows in
  let right := skipn half rows in
  left ++ right = rows /\ length left = half /\ length right = S half.
Proof.
  intros Positive Full; cbn. rewrite length_firstn, length_skipn.
  rewrite Nat.min_l by lia. split; [apply firstn_skipn|lia].
Qed.

(* Non-root nodes have 16 or more rows per leaf and 12 or more children
   per internal node. Each child is at the same level. The proof assumes
   that disjoint authenticated ranges make the counts additive. *)
Fixpoint Occupied (level rows : nat) : Prop :=
  match level with
  | 0 => 16 <= rows
  | S sub => exists children,
      12 <= length children /\ Forall (Occupied sub) children /\
      rows = fold_right Nat.add 0 children
  end.

Lemma sum_at_least_each lower children :
  Forall (fun n => lower <= n) children -> lower * length children <= fold_right Nat.add 0 children.
Proof. intro H; induction H; cbn; rewrite ?Nat.mul_succ_r; lia. Qed.

Theorem occupied_minimum level rows : Occupied level rows -> 16 * 12 ^ level <= rows.
Proof.
  revert rows; induction level as [|level IH]; intros rows O.
  - exact O.
  - destruct O as [kids [L [F ->]]].
    assert (B : Forall (fun n => 16 * 12 ^ level <= n) kids).
    { rewrite Forall_forall in *. intros n I. apply IH, F, I. }
    pose proof (sum_at_least_each _ _ B).
    replace (16 * 12 ^ S level) with (16 * 12 ^ level * 12) by (cbn; nia).
    nia.
Qed.

(* A non-leaf root has at least two children. If admitted distinct keys
   cannot reach this lower bound, a root at the next level cannot exist. *)
Theorem growing_root_has_minimum level children :
  2 <= length children -> Forall (Occupied level) children ->
  2 * (16 * 12 ^ level) <= fold_right Nat.add 0 children.
Proof.
  intros L H. assert (B : Forall (fun n => 16 * 12 ^ level <= n) children).
  { rewrite Forall_forall in *. intros n I. apply occupied_minimum, H, I. }
  pose proof (sum_at_least_each _ _ B); nia.
Qed.

(* Put the incoming rows in the cardinality quote before admission. A
   root with child level >= ceiling is impossible below the threshold;
   this does not authorize applying a cap to an already funded row. *)
Theorem row_bound_excludes_taller_root ceiling cap level children :
  cap < 2 * (16 * 12 ^ ceiling) -> ceiling <= level ->
  2 <= length children -> Forall (Occupied level) children ->
  cap < fold_right Nat.add 0 children.
Proof.
  intros C E L O.
  pose proof (growing_root_has_minimum level children L O).
  assert (12 ^ ceiling <= 12 ^ level) by (apply Nat.pow_le_mono_r; lia).
  lia.
Qed.

(* One split can emit at most two nodes on each old level, plus a new
   root. This prices a supplied path-only implementation, not a walk. *)
Theorem split_write_bound nodes : Forall (fun n => n <= 2) nodes ->
  S (fold_right Nat.add 0 nodes) <= S (2 * length nodes).
Proof. intro H; induction H; cbn; lia. Qed.

Print Assumptions split_full_node.
Print Assumptions occupied_minimum.
Print Assumptions growing_root_has_minimum.
Print Assumptions row_bound_excludes_taller_root.
Print Assumptions split_write_bound.
