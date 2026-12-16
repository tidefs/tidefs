(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Section Leaf.
Context {Key Digest Evidence Bytes : Type}.
Variable authenticated : Key -> Digest -> nat -> Evidence -> Prop.
Variable fresh_read : Evidence -> option Bytes.
Variable checked_slice : Bytes -> nat -> nat -> option Bytes.

Record edge := Edge { key : Key; digest : Digest; bytes : nat }.
Record admitted := Admitted { source : edge; evidence : Evidence }.
Definition valid a := authenticated (key (source a)) (digest (source a))
  (bytes (source a)) (evidence a).
Variable key_eq : forall x y : Key, {x = y} + {x <> y}.
Variable digest_eq : forall x y : Digest, {x = y} + {x <> y}.

Definition matches req a :=
  if key_eq (key req) (key (source a)) then
    if digest_eq (digest req) (digest (source a)) then
      Nat.eqb (bytes req) (bytes (source a)) else false
  else false.

Definition reuse req a := if matches req a then Some (evidence a) else None.
Definition resolved req a offset count :=
  match reuse req a with
  | Some ev => match fresh_read ev with
               | Some body => checked_slice body offset count
               | None => None
               end
  | None => None
  end.

Lemma reuse_is_exact req a ev : valid a -> reuse req a = Some ev ->
  source a = req /\ authenticated (key req) (digest req) (bytes req) ev.
Proof.
  destruct req as [k d n], a as [[k' d' n'] token].
  unfold valid, reuse, matches; simpl.
  destruct (key_eq k k'), (digest_eq d d'); try discriminate.
  destruct (Nat.eqb n n') eqn:E; try discriminate.
  apply Nat.eqb_eq in E. intros A H. inversion H. subst. now split.
Qed.

Lemma reuse_does_not_skip_fresh_failure req a offset count :
  fresh_read (evidence a) = None -> resolved req a offset count = None.
Proof. unfold resolved, reuse. destruct (matches req a); [now intros ->|auto]. Qed.

Definition charge (a : admitted) (prior : list admitted) : nat :=
  if existsb (matches (source a)) prior then 0 else bytes (source a).

Lemma first_reference_charged a prior :
  existsb (matches (source a)) prior = false ->
  charge a prior = bytes (source a).
Proof. unfold charge. now intros ->. Qed.

Lemma repeated_reference_not_charged a prior :
  In a prior -> charge a prior = 0.
Proof.
  intros I. unfold charge.
  assert (existsb (matches (source a)) prior = true) as ->.
  { apply existsb_exists. exists a. split; [exact I|].
    unfold matches. destruct (key_eq (key (source a)) (key (source a))),
      (digest_eq (digest (source a)) (digest (source a))); try contradiction.
    apply Nat.eqb_refl. }
  reflexivity.
Qed.
End Leaf.
Print Assumptions reuse_is_exact.
Print Assumptions reuse_does_not_skip_fresh_failure.
Print Assumptions first_reference_charged.
Print Assumptions repeated_reference_not_charged.
