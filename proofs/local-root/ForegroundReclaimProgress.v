(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import SlotReuse.

(* Addresses are frame ordinals on one freshly verified cut. Caller-side
   authority, including writer incarnation and pins, is checked at installation. *)
Definition select_complete marked first count demand :=
  let xs := batch marked first count demand in
  if length xs =? demand then Some xs else None.

Theorem complete_iff marked first count demand :
  (exists xs, select_complete marked first count demand = Some xs) <->
  demand <= length (filter (eligible marked) (seq first count)).
Proof.
  unfold select_complete, batch. rewrite length_firstn.
  destruct (Nat.eqb_spec (Nat.min demand (length (filter (eligible marked) (seq first count)))) demand) as [E | N].
  - split; [intros; lia | intros; eexists; reflexivity].
  - split; [intros [? H]; discriminate | lia].
Qed.

Lemma nodup_prefix {A} n (xs : list A) : NoDup xs -> NoDup (firstn n xs).
Proof.
  revert xs. induction n as [|n IH]; intros [|x xs] D; cbn; try constructor.
  - inversion D; subst. intro I. apply included_prefix in I. contradiction.
  - inversion D; subst. now apply IH.
Qed.

Theorem exact_and_protected marked first count demand xs :
  select_complete marked first count demand = Some xs -> length xs = demand /\
  NoDup xs /\ (forall s, In s xs -> first <= s < first + count /\ forall p, marked p s = false).
Proof.
  unfold select_complete. destruct (Nat.eqb_spec (length (batch marked first count demand)) demand) as [E|N]; [|discriminate].
  intros [= <-]. split; [exact E|]. split; [|intros; eapply granted_slot; eauto].
  unfold batch. apply nodup_prefix, NoDup_filter, seq_NoDup.
Qed.
