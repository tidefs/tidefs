From Stdlib Require Import Bool Arith List.
Import ListNotations.

(* One resident page and its dirty-index membership, under the cache mutex.
   The governor's decision is an input. An absent key has no index row. *)
Record page := Page {
  dirty : bool; pending : bool; failed : bool; indexed : bool
}.
Definition valid p := indexed p = dirty p /\
  (pending p || failed p = true -> dirty p = true).

Inductive edit := InsertClean | MarkDirty (budget : bool) | Begin |
  Complete (io budget : bool) | Abort | Retire (budget : bool).

Definition update op p :=
  match op with
  | InsertClean => Page false false false false
  | MarkDirty budget =>
      if dirty p || budget then Page true (pending p) (failed p) true else p
  | Begin => if dirty p then Page true true (failed p) true else p
  | Complete io budget =>
      if pending p then
        if io then Page (negb budget) false false (negb budget)
        else Page true false true true
      else p
  | Abort => Page (dirty p) false (failed p) (indexed p)
  | Retire budget =>
      if pending p || failed p || negb budget then p
      else Page false false false false
  end.

Theorem edits_preserve_index : forall op p, valid p -> valid (update op p).
Proof.
  intros op [d q f i]; unfold valid; simpl.
  destruct op; destruct d, q, f, i; simpl in *;
  repeat match goal with b : bool |- _ => destruct b end;
  simpl in *; intuition discriminate.
Qed.

Definition scoped_retire (ino : nat) budget (row : nat * page) :=
  let '(owner, p) := row in
  (owner, if Nat.eqb ino owner && indexed p then update (Retire budget) p else p).
Definition resident_retire (ino : nat) budget (row : nat * page) :=
  let '(owner, p) := row in
  (owner, if Nat.eqb ino owner && dirty p then update (Retire budget) p else p).

Theorem index_selects_same_retirement : forall ino budget rows,
  Forall (fun row => valid (snd row)) rows ->
  map (scoped_retire ino budget) rows = map (resident_retire ino budget) rows.
Proof.
  intros ino budget rows H. induction H as [|[owner p] rows [I _] _ IH].
  - reflexivity.
  - change (scoped_retire ino budget (owner, p) :: map (scoped_retire ino budget) rows =
            resident_retire ino budget (owner, p) :: map (resident_retire ino budget) rows).
    rewrite IH. cbn in I. unfold scoped_retire, resident_retire. now rewrite I.
Qed.

Theorem retirement_keeps_refused_pages : forall ino owner p budget,
  owner <> ino \/ pending p = true \/ failed p = true \/ budget = false ->
  scoped_retire ino budget (owner, p) = (owner, p).
Proof.
  intros ino owner p budget H. unfold scoped_retire.
  destruct (Nat.eqb ino owner) eqn:E; [|reflexivity].
  apply Nat.eqb_eq in E; subst owner.
  destruct (indexed p); [|reflexivity].
  simpl. destruct H as [N|[Q|[F|B]]].
  - contradiction.
  - now rewrite Q.
  - now rewrite F, Bool.orb_true_r.
  - now rewrite B; simpl; rewrite Bool.orb_true_r.
Qed.
