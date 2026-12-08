(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.

(* One already-persisted regular inode. Key 0 is its primary name; every
   other in-scope name is an alias of that inode, not another inode. *)
Definition edit := (nat * bool)%type.
Definition view := nat -> bool.
Definition set (v : view) (e : edit) k := if fst e =? k then snd e else v k.
Definition replay (v : view) log := fold_left set log v.
Definition last_edit log k := fold_left (fun old (e : edit) =>
  if fst e =? k then Some (snd e) else old) log None.
Definition assign (v : view) k (result : option bool) :=
  match result with Some present => present | None => v k end.

Lemma replay_lookup_from log k old :
  fold_left (fun prior (e : edit) => if fst e =? k then Some (snd e) else prior)
    log old =
  match last_edit log k with Some v => Some v | None => old end.
Proof.
  revert old; induction log as [|[key val] rest IH]; intro old; [reflexivity|].
  unfold last_edit at 1; cbn [fold_left fst snd]. rewrite !IH.
  destruct (last_edit rest k), (key =? k); reflexivity.
Qed.

Theorem replay_lookup v log k : replay v log k = assign v k (last_edit log k).
Proof.
  revert v; induction log as [|[key val] rest IH]; intro v; [reflexivity|].
  cbn [replay fold_left]; fold (replay (set v (key, val)) rest).
  rewrite IH. unfold last_edit at 2; cbn [fold_left fst snd]; rewrite replay_lookup_from.
  unfold assign, set; cbn [fst snd]. destruct (last_edit rest k), (key =? k); reflexivity.
Qed.

Theorem replay_twice v log k : replay (replay v log) log k = replay v log k.
Proof. rewrite replay_lookup at 1. unfold assign. destruct (last_edit log k) eqn:E; [now rewrite replay_lookup, E|reflexivity]. Qed.

Inductive history := Baseline | Add | Reuse.
Definition plan h n : list edit := match h with
  | Baseline => []
  | Add => [(n + 1, true)]
  | Reuse => [(1,false); (n+1,true); (1,true); (2,false); (n+2,true); (n+3,true)]
  end.
Definition initial n k := k <=? n.
Definition live h n k := replay (initial n) (plan h n) k.
Definition keys h n := filter (live h n) (seq 0 (n + 4)).
Theorem enumerates h n k : In k (keys h n) <-> k < n + 4 /\ live h n k = true.
Proof.
  unfold keys. rewrite filter_In, in_seq, Nat.add_0_l.
  split; [intros [[_ U] E] | intros [U E]]; auto using Nat.le_0_l.
Qed.
Theorem enumerates_once h n : NoDup (keys h n).
Proof. unfold keys. apply NoDup_filter, seq_NoDup. Qed.

Definition alias := (nat * (nat * nat))%type.
Definition expected h n ino : list alias :=
  let names := keys h n in map (fun k => (k, (ino, length names))) names.
Definition same (a b : alias) :=
  (fst a =? fst b) && (fst (snd a) =? fst (snd b)) && (snd (snd a) =? snd (snd b)).
Fixpoint match_aliases want got := match want, got with
  | [], [] => true
  | a :: rest, b :: tl => same a b && match_aliases rest tl
  | _, _ => false
  end.
Definition accepts h n ino := match_aliases (expected h n ino).

Lemma same_exact a b : same a b = true <-> a = b.
Proof. destruct a as [k [i n]], b as [l [j m]]. unfold same; cbn [fst snd].
  rewrite !andb_true_iff, !Nat.eqb_eq; intuition congruence.
Qed.
Theorem accepts_exact h n ino recorded : accepts h n ino recorded = true <-> recorded = expected h n ino.
Proof.
  unfold accepts. generalize (expected h n ino); intro want. revert recorded.
  induction want as [|a rest IH]; intros [|b tl]; simpl; try (split; intuition discriminate).
  rewrite andb_true_iff, IH, same_exact. intuition congruence.
Qed.
