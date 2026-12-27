(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Lia.
Import ListNotations.

(* Each successful exclusive lock is a distinct slot in the same fixed
   roster, including slots held temporarily by a failed reservation. *)
Definition bounded (cap : nat) (held : list nat) :=
  NoDup held /\ incl held (seq 0 cap).

Theorem locks_bound_admission cap held : bounded cap held -> length held <= cap.
Proof.
  intros [Unique InRoster].
  apply NoDup_incl_length in InRoster; [now rewrite length_seq in InRoster | exact Unique].
Qed.

Theorem acquire_free_slot cap held slot :
  bounded cap held -> slot < cap -> ~ In slot held -> bounded cap (slot :: held).
Proof.
  intros [Unique InRoster] Range Free. split; [now constructor |].
  intros s [Same | Old].
  - subst. apply in_seq. lia.
  - now apply InRoster.
Qed.

(* Rollback, successful join and owner exit only discard locks. *)
Theorem release_slots cap before after :
  bounded cap (before ++ after) -> bounded cap after.
Proof.
  intros [Unique InRoster]. split.
  - clear InRoster. induction before as [|s rest IH].
    + exact Unique.
    + simpl in Unique. inversion Unique as [| y ys NotIn Tail]. now apply IH.
  - intros s Member. apply InRoster. apply in_or_app. now right.
Qed.

(* All Pool processes exclude the same last host slot for optional work.
   Each successful flock adds a distinct slot; temporary claims follow
   the same bound. Joining or rollback only removes claims. *)
Theorem optional_locks_leave_one_slot cap held :
  0 < cap -> bounded (pred cap) held ->
  ~ In (pred cap) held /\ S (length held) <= cap.
Proof.
  intros Positive Bounds. split.
  - intros Member. destruct Bounds as [_ InRoster].
    apply InRoster, in_seq in Member. lia.
  - pose proof (locks_bound_admission _ _ Bounds). lia.
Qed.

(* Automatic Linux rosters use a suffix of the same host-local slot names.
   Distinct CPU allowances do not create disjoint additional capacity.
   An optional group excludes the last name even for unequal suffixes. *)
Module AutomaticRoster.
Definition names (maximum count : nat) := seq (maximum - count) count.
Lemma smaller_is_subset max n m : n <= m -> m <= max -> incl (names max n) (names max m).
Proof. unfold incl, names. intros H G x I. apply in_seq in I. apply in_seq. lia. Qed.
Lemma foreground_slot max n : 0 < n -> n <= max -> In (max - 1) (names max n).
Proof. unfold names. intros. apply in_seq. lia. Qed.
Lemma no_optional_claim max n : 0 < n -> n <= max ->
  ~ In (max - 1) (seq (max - n) (n - 1)).
Proof. intros H G I. apply in_seq in I. lia. Qed.
Print Assumptions smaller_is_subset.
Print Assumptions foreground_slot.
Print Assumptions no_optional_claim.
End AutomaticRoster.
