From Stdlib Require Import List Bool Arith.
Import ListNotations.

(* Key identity represents the transaction, metadata role, and inode. Rust
   uses domain-separated object keys; collisions are outside this model.
   A retained entry's birth is not the attempted transaction. *)
Definition entry := (nat * (nat * nat))%type.
Definition choose (tx role inode : nat) (prior : option nat) : entry :=
  (match prior with Some birth => birth | None => tx end, (role, inode)).

Definition written (tx role : nat) (rows : list entry) : list nat :=
  map (fun r => snd (snd r))
      (filter (fun r => Nat.eqb (fst r) tx && Nat.eqb (fst (snd r)) role) rows).

Definition emit (tx role : nat) (rows : list (nat * option nat)) : list entry :=
  map (fun r => choose tx role (fst r) (snd r)) rows.

Definition noted (rows : list (nat * option nat)) : list nat :=
  map fst (filter (fun r => match snd r with Some _ => false | None => true end) rows).

Theorem notes_equal_selected_transaction_keys tx role rows :
  Forall (fun r => match snd r with Some birth => birth <> tx | None => True end) rows ->
  written tx role (emit tx role rows) = noted rows.
Proof.
  intro H. induction H as [|[inode prior] tail Hold _ IH].
  - reflexivity.
  - destruct prior as [birth|].
    + change (birth <> tx) in Hold. apply Nat.eqb_neq in Hold.
      unfold written, emit, noted in *. cbn [map filter fst snd choose].
      now rewrite Hold.
    + unfold written, emit, noted in *. cbn [map filter fst snd choose].
      rewrite !Nat.eqb_refl. cbn. f_equal. exact IH.
Qed.

(* Even if an already tracked birth equals this tx, omitting that inode's
   redundant assignment has no effect on the published birth table. *)
Definition install (tx : nat) (prior : option nat) (written : bool) :=
  if written then Some tx else prior.

Theorem redundant_birth_assignment_no_effect tx birth :
  install tx (Some birth) (Nat.eqb birth tx) = install tx (Some birth) false.
Proof. unfold install. destruct (Nat.eqb birth tx) eqn:E; auto.
  now apply Nat.eqb_eq in E; subst.
Qed.

Theorem other_roles_contribute_no_write_ids tx role other rows :
  other <> role -> written tx role (emit tx other rows) = [].
Proof.
  intro H. apply Nat.eqb_neq in H. induction rows as [|[inode prior] tail IH].
  - reflexivity.
  - unfold written, emit in *. cbn [map filter fst snd choose].
    now rewrite H, andb_false_r.
Qed.

(* The attempted rows are private. A clean refusal skips the whole attempt;
   a staging error refuses the operation instead of applying any notes. *)
Inductive attempt := Refused | Failed | Sealed (ids : list nat).
Fixpoint accepted (trials : list attempt) : option (list nat) :=
  match trials with
  | [] => None
  | Refused :: tail => accepted tail
  | Failed :: _ => None
  | Sealed ids :: _ => Some ids
  end.

Theorem occupied_attempts_cannot_leak_ids n ids tail :
  accepted (repeat Refused n ++ Sealed ids :: tail) = Some ids.
Proof. induction n; simpl; auto. Qed.

Theorem staging_failure_cannot_apply_ids n tail :
  accepted (repeat Refused n ++ Failed :: tail) = None.
Proof. induction n; simpl; auto. Qed.

Print Assumptions notes_equal_selected_transaction_keys.
Print Assumptions other_roles_contribute_no_write_ids.
Print Assumptions occupied_attempts_cannot_leak_ids.
Print Assumptions staging_failure_cannot_apply_ids.
Print Assumptions redundant_birth_assignment_no_effect.
