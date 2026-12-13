(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Bool.
Import ListNotations.

(* Admission obtains owners by verifying the exact selected manifest and row
   bodies. Packed inodes do not grant an independently editable row. Indices
   stay local to those manifest bytes; they are not storage authority. *)
Inductive role := Other | Inode | Directory.
Definition role_eq (a b : role) : {a = b} + {a <> b}.
Proof. decide equality. Defined.
Definition editable (kind : role) (owner : nat) (r : role * nat) :=
  if role_eq kind (fst r) then Nat.eqb owner (snd r) else false.

Fixpoint address (kind : role) (owner : nat) (rows : list (role * nat)) : option nat :=
  match rows with
  | [] => None
  | r :: rs => if editable kind owner r then Some 0 else option_map S (address kind owner rs)
  end.

Theorem found_address_checks_role_and_owner kind owner rows i :
  address kind owner rows = Some i -> nth_error rows i = Some (kind, owner).
Proof.
  revert i; induction rows as [|[tag n] rs IH]; intros i H; [discriminate|].
  simpl in H; unfold editable in H; simpl in H.
  destruct (role_eq kind tag) as [->|N]; [destruct (owner =? n) eqn:E|].
  - apply Nat.eqb_eq in E; now inversion H; subst.
  - destruct (address _ _ _) as [j|] eqn:A; inversion H; subst; simpl; auto.
  - destruct (address _ _ _) as [j|] eqn:A; inversion H; subst; simpl; auto.
Qed.

Theorem unique_binding_matches_scan kind owner rows i :
  nth_error rows i = Some (kind, owner) ->
  (forall j, nth_error rows j = Some (kind, owner) -> j = i) ->
  address kind owner rows = Some i.
Proof.
  revert i; induction rows as [|[tag n] rs IH]; intros [|i] H U; simpl in *; try discriminate.
  - inversion H; subst. unfold editable; simpl. destruct (role_eq kind kind); [now rewrite Nat.eqb_refl|contradiction].
  - destruct (editable kind owner (tag, n)) eqn:E.
    + unfold editable in E; simpl in E. destruct (role_eq kind tag); [|discriminate].
      apply Nat.eqb_eq in E; subst. specialize (U 0 eq_refl); discriminate.
    + assert (A : address kind owner rs = Some i).
      { apply IH; [exact H|]. intros j J; specialize (U (S j) J); now inversion U. }
      now rewrite A.
Qed.

Theorem index_is_not_authority (verified : bool) kind owner rows i :
  (if verified then address kind owner rows else None) = Some i ->
  verified = true /\ nth_error rows i = Some (kind, owner).
Proof. destruct verified; intros H; [split; [reflexivity|now apply found_address_checks_role_and_owner]|discriminate]. Qed.

Print Assumptions found_address_checks_role_and_owner.
Print Assumptions unique_binding_matches_scan.
Print Assumptions index_is_not_authority.
