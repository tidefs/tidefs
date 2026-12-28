(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith List Lia.
Import ListNotations.

(* Each retaining name contributes once, including aliases. A bookmark
   contributes nothing. The floor is max(generation, 1 + each live tx). *)
Fixpoint bill (rows : list (option nat)) (tx : nat) :=
  match rows with
  | [] => 0
  | None :: more => bill more tx
  | Some x :: more => (if x =? tx then 1 else 0) + bill more tx
  end.
Definition covers (rows : list (option nat)) (floor : nat) :=
  forall tx, 0 < bill rows tx -> tx < floor.
Theorem add_root rows x n : covers (Some x :: rows) n <-> x < n /\ covers rows n.
Proof.
  unfold covers. split.
  - intro H. split.
    + apply H. simpl. rewrite Nat.eqb_refl. lia.
    + intros tx B. apply H. simpl. lia.
  - intros [X C] tx. simpl. destruct (Nat.eqb_spec x tx); subst; auto.
Qed.
Theorem alias_not_freed rows tx : 0 < bill (Some tx :: rows) tx.
Proof. simpl. rewrite Nat.eqb_refl. lia. Qed.
Theorem bookmark_preserves_floor rows n : covers (None :: rows) n <-> covers rows n.
Proof. reflexivity. Qed.
Theorem replace_root rows old next n : covers (Some old :: rows) n ->
  next < n -> covers (Some next :: rows) n.
Proof. rewrite !add_root. intuition. Qed.
Print Assumptions add_root.
Print Assumptions alias_not_freed.
Print Assumptions bookmark_preserves_floor.
Print Assumptions replace_root.


Module SnapshotContinuity.
(* A new immutable catalog lineage or any touched snapshot binding moves
   the invalidation frontier at successful selection only. An open table
   cannot lend an observation across this cut, even on an A-B-A change. *)
Definition transition (change : bool) (prior next : nat) :=
  if change then next else prior.
Theorem same_lineage change birth root next : birth <= root -> root < next ->
  transition change birth next = birth -> change = false.
Proof. unfold transition. destruct change; intuition lia. Qed.
Theorem unchanged birth next : transition false birth next = birth.
Proof. reflexivity. Qed.
Theorem no_aba birth root first second edit : birth <= root -> root < first -> first < second ->
  transition edit (transition true birth first) second <> birth.
Proof. unfold transition. destruct edit; lia. Qed.
Print Assumptions same_lineage.
Print Assumptions unchanged.
Print Assumptions no_aba.
End SnapshotContinuity.
