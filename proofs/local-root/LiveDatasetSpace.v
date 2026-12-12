(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

(* Samples are scoped to one owner and keyed by stable dataset identity.
   The pair comes from one completed authoritative observation. A busy read
   does not advance it, and an unmounted row does not expose a past sample. *)
Record Space := sample { used : nat; available : nat }.
Inductive Observation := Measured (space : Space) | Busy | Unavailable.
Inductive Report := Current (space : Space) | LastObserved (space : Space) | Unknown.

Definition report (mounted : bool) (observation : Observation) (previous : option Space) :=
  if mounted then
    match observation with
    | Measured space => Current space
    | Busy => match previous with Some space => LastObserved space | None => Unknown end
    | Unavailable => Unknown
    end
  else Unknown.

Theorem no_stale_value_is_current mounted observation previous space :
  report mounted observation previous = Current space ->
  mounted = true /\ observation = Measured space.
Proof. destruct mounted, observation, previous; simpl; intros H; inversion H; auto. Qed.

Theorem busy_returns_the_last_pair space :
  report true Busy (Some space) = LastObserved space.
Proof. reflexivity. Qed.

Theorem busy_without_history_is_unknown : report true Busy None = Unknown.
Proof. reflexivity. Qed.

Theorem detached_is_unknown observation previous :
  report false observation previous = Unknown.
Proof. reflexivity. Qed.

Theorem unavailable_is_not_a_stale_sample mounted previous :
  report mounted Unavailable previous = Unknown.
Proof. now destruct mounted. Qed.
