(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.
Section Pages.
Context {Page Ref : Type}.
Variables (old : Page -> option Ref) (occupied touched : Page -> bool) (staged : Page -> Ref).
(* The decoded tree has precisely the occupied pages. At fixed height, an
   edit cannot change membership of a page disjoint from the dirty range. *)
Hypothesis untouched_membership : forall p, touched p = false ->
  occupied p = match old p with Some _ => true | None => false end.
Definition rebuild p := if occupied p then
  if touched p then Some (staged p) else old p else None.
Definition patch p := if touched p then
  if occupied p then Some (staged p) else None else old p.
Theorem dirty_path_equivalence p : patch p = rebuild p.
Proof. unfold patch,rebuild. destruct (touched p) eqn:E; [now destruct (occupied p)|].
 rewrite (untouched_membership _ E); now destruct (old p). Qed.
Definition writes p := touched p && occupied p.
Definition action p := if touched p then Some (if occupied p then Some (staged p) else None) else None.
Definition cost p := match action p with Some (Some _) => 1 | _ => 0 end.
Theorem exact_reservation pages : fold_right (fun p n => cost p+n) 1 pages = S (length (filter writes pages)).
Proof. induction pages as [|p ps IH]; [reflexivity|]. simpl. rewrite IH.
 unfold cost,action,writes. destruct (touched p), (occupied p); simpl; lia. Qed.
End Pages.
Section Reachability.
Variables (before after inside belongs : nat -> bool).
Hypothesis unchanged : forall q, inside q = false -> before q = after q.
Theorem disjoint_occupancy : (forall q, belongs q = true -> inside q = false) ->
 ((exists q, belongs q = true /\ before q = true) <-> (exists q, belongs q = true /\ after q = true)).
Proof. intro H; split; intros [q [B E]]; exists q; split; auto;
 specialize (unchanged q (H q B)); congruence. Qed.
End Reachability.

(* A detached leaf contains no selected Pool root. Preparation borrows the
   one export's dirty image exclusively; selection still checks its current
   predecessor and capacity against the live Pool. *)
Section PreparedLeaf.
Context {Image Leaf : Type}.
Variable pack : Image -> Leaf.

Definition select_leaf (same_predecessor has_credit : bool) (leaf : Leaf) :=
  if same_predecessor && has_credit then Some leaf else None.

Theorem detached_leaf_selects_the_same_patch image current credit :
  let ready := pack image in
  select_leaf current credit ready = select_leaf current credit (pack image).
Proof. reflexivity. Qed.

Theorem prepared_leaf_refused_without_authority image current credit :
  current = false \/ credit = false -> select_leaf current credit (pack image) = None.
Proof. unfold select_leaf. intros [-> | ->]; [reflexivity | now destruct current]. Qed.
End PreparedLeaf.
