(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List Arith Lia.
Import ListNotations.

(* One observation per elapsed tick, after clipping by the last file sync.
   Each counted syscall is nested in an authenticated worker barrier frame.
   Boolean union counts time occupied by either worker exactly once. *)
Definition covered (spans : list (nat * nat)) t :=
  existsb (fun '(a,b) => (a <=? t) && (t <? b)) spans.
Definition wall spans ticks := length (filter (covered spans) ticks).

Theorem nested_syscalls_covered sync barriers t :
  (forall a b, In (a,b) sync -> exists c d, In (c,d) barriers /\ c <= a /\ b <= d) ->
  covered sync t = true -> covered barriers t = true.
Proof.
  intros H E. apply existsb_exists in E as [[a b] [I X]].
  apply andb_true_iff in X as [A B]. apply Nat.leb_le in A. apply Nat.ltb_lt in B.
  destruct (H a b I) as [c [d [J [C D]]]]. apply existsb_exists.
  exists (c,d). split; [exact J|]. apply andb_true_iff.
  split; [apply Nat.leb_le|apply Nat.ltb_lt]; lia.
Qed.

Theorem adding_an_overlapping_observation_does_not_double_count a b rest t :
  covered ((a,b)::(a,b)::rest) t = covered ((a,b)::rest) t.
Proof. simpl. destruct ((a <=? t) && (t <? b)); reflexivity. Qed.

Theorem barrier_wall_partitions sync barriers ticks :
  (forall a b, In (a,b) sync -> exists c d, In (c,d) barriers /\ c <= a /\ b <= d) ->
  wall sync ticks + length (filter (fun t => covered barriers t && negb (covered sync t)) ticks)
    = wall barriers ticks.
Proof.
  intro H. induction ticks as [|t ts IH]; [reflexivity|]. unfold wall in *. simpl.
  destruct (covered sync t) eqn:S; [rewrite (nested_syscalls_covered sync barriers t H S); simpl; lia|].
  destruct (covered barriers t); simpl; lia.
Qed.

Print Assumptions nested_syscalls_covered.
Print Assumptions adding_an_overlapping_observation_does_not_double_count.
Print Assumptions barrier_wall_partitions.
