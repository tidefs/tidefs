(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One Pool transition for an observation, an irrevocable copy and its
   verified join. No read, including a failed one, authorizes a copy. *)
Inductive state := Idle | Reserved (birth : nat) | Finished | Fenced.
Definition reserve current expected (quiet paid : bool) :=
  if (current =? expected) && quiet && paid then Reserved expected else Idle.
Definition finish current s (verified : bool) := match s with
  | Reserved e => if (current =? e) && verified then Finished else Fenced
  | _ => s
  end.
Theorem old_observation c e q p : c <> e -> reserve c e q p = Idle.
Proof. unfold reserve. rewrite <- Nat.eqb_neq. intro H. now rewrite H. Qed.
Theorem paid_once c e q p n : reserve c e q p = Reserved n ->
  c = e /\ q = true /\ p = true /\ n = e.
Proof.
  unfold reserve. destruct ((c =? e) && q && p) eqn:E; [|discriminate].
  apply andb_true_iff in E as [E Hp].
  apply andb_true_iff in E as [He Hq].
  apply Nat.eqb_eq in He.
  intro H. injection H as Hn. repeat split; congruence.
Qed.
Theorem lost_turn c e : finish c (Reserved e) false = Fenced.
Proof. simpl. now rewrite andb_false_r. Qed.
Theorem exact_join c e v : finish c (Reserved e) v = Finished -> c = e /\ v = true.
Proof. simpl. destruct ((c =? e) && v) eqn:E; try discriminate.
  rewrite andb_true_iff, Nat.eqb_eq in E. auto. Qed.
Print Assumptions old_observation.
Print Assumptions paid_once.
Print Assumptions lost_turn.
Print Assumptions exact_join.
