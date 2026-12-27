(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The suspect replica is not a new immutable key. The replacement and
   the pending death carry the very same reserved generation. *)
Record Stamp := Bound { import_id : nat; writer : nat; pool_generation : nat;
  dataset : nat; live_root : nat; retained_roots : nat; key : nat;
  source : nat; target : nat; old_birth : nat; old_receipt : nat;
  pending_death : nat; digest : nat }.
Definition same (a b : Stamp) : {a=b} + {a<>b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Definition granted s := negb (source s =? target s) && (old_receipt s <? pending_death s).
Inductive Transfer := Unissued | Posted | Unknown | Written | Synchronized | ReadBack.
Inductive Action := RetryExact | Await | Reopen | SyncTarget | VerifyTarget | Publish (generation : nat).
Definition advance base live t :=
  if same base live then
    if granted base then match t with
      | Unissued => RetryExact
      | Posted => Await
      | Unknown => Reopen
      | Written => SyncTarget
      | Synchronized => VerifyTarget
      | ReadBack => Publish (pending_death base)
      end else Reopen
  else Reopen.
Theorem no_second_attempt a b t : advance a b t = RetryExact -> a=b /\ t=Unissued.
Proof. unfold advance. destruct (same a b); try discriminate.
  destruct (granted a); try discriminate. destruct t; try discriminate. auto. Qed.
Theorem receipt_authority a b t g : advance a b t = Publish g ->
  a=b /\ source a <> target a /\ old_receipt a < pending_death a /\
  t=ReadBack /\ g=pending_death a.
Proof. unfold advance. destruct (same a b); try discriminate.
  destruct (granted a) eqn:G; try discriminate. destruct t; try discriminate.
  intro H. inversion H. unfold granted in G. apply andb_true_iff in G.
  destruct G as [N L]. apply negb_true_iff in N. apply Nat.eqb_neq in N.
  apply Nat.ltb_lt in L. auto. Qed.
Theorem no_guess a b : advance a b Unknown = Reopen.
Proof. unfold advance. destruct (same a b), (granted a); reflexivity. Qed.
Theorem no_lifetime_alias a b t : old_birth a <> old_birth b -> advance a b t = Reopen.
Proof. intros. unfold advance. destruct (same a b); congruence. Qed.
Print Assumptions no_second_attempt.
Print Assumptions receipt_authority.
Print Assumptions no_guess.
Print Assumptions no_lifetime_alias.
