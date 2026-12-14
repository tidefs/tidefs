(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

Inductive admission := ByPath | ByHandle | BadHandle.

Definition admit_resize (lookup : nat -> option nat) inode supplied :=
  match supplied with
  | None => ByPath
  | Some handle =>
      match lookup handle with
      | Some owner => if Nat.eqb owner inode then ByHandle else BadHandle
      | None => BadHandle
      end
  end.

Definition resize (route : admission) (old new : nat) :=
  match route with
  | BadHandle => old
  | ByPath | ByHandle => new
  end.

Lemma released_handle_cannot_resize lookup inode h old new :
  lookup h = None ->
  admit_resize lookup inode (Some h) = BadHandle /\
  resize (admit_resize lookup inode (Some h)) old new = old.
Proof. intro Released. simpl. rewrite Released. auto. Qed.

Lemma foreign_handle_cannot_resize lookup inode h owner old new :
  lookup h = Some owner -> owner <> inode ->
  admit_resize lookup inode (Some h) = BadHandle /\
  resize (admit_resize lookup inode (Some h)) old new = old.
Proof. intros Found Other. simpl. rewrite Found.
  apply Nat.eqb_neq in Other. now rewrite Other. Qed.

Lemma path_or_exact_handle_can_resize lookup inode h :
  lookup h = Some inode ->
  admit_resize lookup inode None = ByPath /\
  admit_resize lookup inode (Some h) = ByHandle.
Proof. intro Found. simpl. now rewrite Found, Nat.eqb_refl. Qed.

Print Assumptions released_handle_cannot_resize.
Print Assumptions foreign_handle_cannot_resize.
Print Assumptions path_or_exact_handle_can_resize.
