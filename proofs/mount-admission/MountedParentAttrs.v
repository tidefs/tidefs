(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.

Record parent := { children : nat; cached_links : option nat }.
Definition links p := 2 + children p.
Definition observe p := match cached_links p with Some n => n | None => links p end.
Definition valid p := forall n, cached_links p = Some n -> n = links p.
Definition refresh p := {| children := children p; cached_links := Some (links p) |}.
(* While holding the same owner used to read and fill the cache, remove
   the old snapshot on success before releasing the mutation result. *)
Definition mutate p adjust (succeeded : bool) :=
  if succeeded then {| children := adjust (children p); cached_links := None |} else p.

Lemma valid_cache_reports_current p : valid p -> observe p = links p.
Proof. unfold valid, observe. destruct (cached_links p) as [n|] eqn:H; auto. Qed.
Lemma fill_preserves_authority p : valid (refresh p).
Proof. intros n H. now inversion H. Qed.
Lemma successful_mutation_replies_current p adjust :
  observe (mutate p adjust true) = 2 + adjust (children p).
Proof. reflexivity. Qed.
Lemma refusal_preserves_observation p adjust : observe (mutate p adjust false) = observe p.
Proof. reflexivity. Qed.
Lemma read_then_mutate_cannot_leave_old_fill p adjust :
  valid (mutate (refresh p) adjust true).
Proof. intros n H. discriminate H. Qed.
Print Assumptions valid_cache_reports_current.
Print Assumptions fill_preserves_authority.
Print Assumptions successful_mutation_replies_current.
Print Assumptions refusal_preserves_observation.
Print Assumptions read_then_mutate_cannot_leave_old_fill.
