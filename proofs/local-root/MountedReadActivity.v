(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List.
Import ListNotations.

(* Model one additive field. Grouping and order also preserve a saturated
   counter: clipping nonnegative sums to the same cap can be done at
   the end. This model checks grouping and coverage, not the Rust cap. *)
Record full_sample := Full { counter : nat; residency : nat; history : nat }.
Definition counter_of (s : option full_sample) : option nat := option_map counter s.
Definition add (a b : option nat) : option nat :=
  match a, b with Some x, Some y => Some (x + y) | _, _ => None end.
Definition counters (retired : option nat) (live : list (option nat)) :=
  fold_left add live retired.
Fixpoint full_live (live : list (option full_sample)) :=
  match live with [] => Some 0 | s :: tail => add (counter_of s) (full_live tail) end.

Lemma add_assoc a b c : add (add a b) c = add a (add b c).
Proof. destruct a, b, c; simpl; try reflexivity. now rewrite Nat.add_assoc. Qed.

Lemma add_comm a b : add a b = add b a.
Proof. destruct a, b; simpl; try reflexivity. now rewrite Nat.add_comm. Qed.

Theorem counter_projection_keeps_full_activity retired live :
  counters retired (map counter_of live) = add (full_live live) retired.
Proof.
  revert retired. induction live as [|s tail IH]; intros retired; simpl.
  - now destruct retired.
  - unfold counters in *. simpl. rewrite IH.
    rewrite (add_comm (full_live tail) (add retired (counter_of s))).
    rewrite (add_comm retired (counter_of s)), add_assoc.
    now rewrite (add_comm retired (full_live tail)), <- add_assoc.
Qed.

Lemma unavailable_stays_unavailable live : counters None live = None.
Proof. induction live as [|[n|] tail IH]; simpl; auto. Qed.

Theorem incomplete_activity_never_returns_a_sum retired live :
  retired = None \/ In None live -> counters retired live = None.
Proof.
  intros [-> | Missing]; [apply unavailable_stays_unavailable |].
  revert retired. induction live as [|s tail IH]; intros retired; simpl in *; [contradiction|].
  destruct Missing as [-> | Missing]; [destruct retired; apply unavailable_stays_unavailable | auto].
Qed.

(* The two tables are sampled independently. A missing reply-cache
   observation must not suppress a complete payload sum, or vice versa. *)
Definition two_activity retired_reads live_reads retired_attrs live_attrs :=
  (counters retired_reads live_reads, counters retired_attrs live_attrs).

Theorem complete_activity_survives_peer_refusal
    known_retired known_live total missing_retired missing_live :
  counters known_retired known_live = Some total ->
  missing_retired = None \/ In None missing_live ->
  two_activity known_retired known_live missing_retired missing_live = (Some total, None) /\
  two_activity missing_retired missing_live known_retired known_live = (None, Some total).
Proof.
  intros Known Missing. unfold two_activity.
  pose proof (incomplete_activity_never_returns_a_sum missing_retired missing_live Missing) as Absent.
  now rewrite Known, Absent.
Qed.

Print Assumptions counter_projection_keeps_full_activity.
Print Assumptions incomplete_activity_never_returns_a_sum.
Print Assumptions complete_activity_survives_peer_refusal.

(* Report the known closed-mount contribution even when the live total
   cannot be observed. Unknown retirement still makes the total unknown. *)
Definition read_report retired live := (counters retired live, retired).

Theorem read_report_keeps_known_retirement n live :
  In None live -> read_report (Some n) live = (None, Some n).
Proof.
  intros Missing. unfold read_report.
  now rewrite incomplete_activity_never_returns_a_sum by auto.
Qed.

Theorem read_report_without_live_mounts retired :
  read_report retired [] = (retired, retired).
Proof. reflexivity. Qed.

Print Assumptions read_report_keeps_known_retirement.
Print Assumptions read_report_without_live_mounts.
