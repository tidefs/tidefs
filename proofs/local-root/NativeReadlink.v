(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* The caller has already checked ordinary graph binding and physical
   receipt/content authentication. An abstract dense extent covers the
   exact inode size. No C string is accepted from storage as-is. *)
Definition admit (link checked dense : bool) (size : nat)
                 (bytes : list nat) : option (list nat) :=
  if link && checked && dense && (0 <? size) && (size <=? 4095) &&
     (size =? length bytes) && negb (existsb (Nat.eqb 0) bytes)
  then Some (bytes ++ [0]) else None.

Theorem no_unchecked_or_sparse_target kind size bytes :
  admit kind false true size bytes = None /\
  admit kind true false size bytes = None.
Proof. now destruct kind. Qed.

Theorem returned_link_is_exact kind checked dense size bytes emitted :
  admit kind checked dense size bytes = Some emitted ->
  emitted = bytes ++ [0] /\ length bytes = size /\ ~ In 0 bytes.
Proof.
  unfold admit.
  destruct (_ && _) eqn:E; [|discriminate]. intros H; inversion H.
  apply andb_true_iff in E as [E Z].
  apply andb_true_iff in E as [_ L]. apply Nat.eqb_eq in L.
  repeat split; try congruence.
  apply negb_true_iff in Z. intros Hin.
  assert (existsb (Nat.eqb 0) bytes = true) as Y.
  { apply existsb_exists. exists 0. now split. }
  congruence.
Qed.

Theorem no_embedded_terminator kind checked dense size before after :
  admit kind checked dense size (before ++ 0 :: after) = None.
Proof.
  unfold admit. rewrite existsb_app. simpl. rewrite orb_true_r.
  rewrite andb_false_r. reflexivity.
Qed.

(* The view at this inode is read under the writer lock. The copied
   list belongs to lookup, not to the graph that publication replaces.
   Allocation failure and a fenced writer cannot expose a target. *)
Record View := view { fenced : bool; checked_target : option (list nat) }.
Definition copy_target v allocated :=
  if fenced v || negb allocated then None else checked_target v.
Definition replace_view (_ next : View) := next.
Definition regular_edit (v : View) := replace_view v (view false (checked_target v)).

Theorem fenced_view_never_supplies_target target allocated :
  copy_target (view true target) allocated = None.
Proof. reflexivity. Qed.

Theorem failed_copy_never_supplies_target v :
  copy_target v false = None.
Proof. now destruct v as [[] target]. Qed.

Theorem owned_copy_survives_view_replacement v next bytes :
  copy_target v true = Some bytes ->
  let held := copy_target v true in
  let install := (replace_view v next, held) in snd install = Some bytes.
Proof. exact (fun H => H). Qed.

(* A regular-file edit that preserves the signed link binding has the
   same observable target after verified reread. This is not a theorem
   that a particular mutator preserves every on-media dependency. *)
Theorem preserved_binding_same_target target :
  copy_target (regular_edit (view false target)) true =
  copy_target (view false target) true.
Proof. reflexivity. Qed.

Print Assumptions no_unchecked_or_sparse_target.
Print Assumptions returned_link_is_exact.
Print Assumptions no_embedded_terminator.
Print Assumptions fenced_view_never_supplies_target.
Print Assumptions failed_copy_never_supplies_target.
Print Assumptions owned_copy_survives_view_replacement.
Print Assumptions preserved_binding_same_target.
