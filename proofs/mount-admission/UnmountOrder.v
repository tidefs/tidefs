(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* The in-process FUSE fixture owns the backing store. Detaching the mount
   does not acknowledge the worker's final access to that store. This is
   an ordering model, not a model of successful persistence or liveness. *)
Require Import List.
Import ListNotations.

Inductive event := Unmount | WorkerExit | Join | RemoveStore | ReopenStore | Wait.
Inductive stage := Serving | Stopping | Exited | Joined | Released.
Definition step (p : stage) (e : event) : option stage :=
  match e, p with
  | Wait, _ => Some p
  | Unmount, Serving => Some Stopping
  | WorkerExit, Stopping => Some Exited
  | Join, Exited => Some Joined
  | RemoveStore, Joined | ReopenStore, Joined => Some Released
  | _, _ => None
  end.
Fixpoint run (p : stage) (events : list event) : option stage :=
  match events with
  | nil => Some p
  | cons e rest => match step p e with Some q => run q rest | None => None end
  end.
Lemma release_requires_join p e q :
  (e = RemoveStore \/ e = ReopenStore) -> step p e = Some q -> p = Joined.
Proof. intros [H | H]; subst e; destruct p; simpl; congruence. Qed.
Lemma join_observes_exit p q : step p Join = Some q -> p = Exited /\ q = Joined.
Proof. destruct p; simpl; intuition congruence. Qed.
Lemma waits_are_not_a_join (n : nat) :
  run Stopping (List.repeat Wait n) = Some Stopping.
Proof. induction n; simpl; auto. Qed.
Example detach_then_cleanup_is_not_safe : run Serving (Unmount :: RemoveStore :: nil) = None.
Proof. reflexivity. Qed.
Example joined_reopen : run Serving (Unmount :: WorkerExit :: Join :: ReopenStore :: nil) = Some Released.
Proof. reflexivity. Qed.

(* A remount read used as persistence evidence must start without the previous
   session's cached value. `disk` abstracts the value the reopened store can
   actually return; this does not assert an fsync or crash guarantee. *)
Definition read_after_reopen {A : Type} (p : stage) (disk cache : option A) :=
  match step p ReopenStore with
  | Some _ => match cache with Some x => Some x | None => disk end
  | None => None
  end.
Lemma cold_read_witness {A : Type} p (disk : option A) x :
  read_after_reopen p disk None = Some x <-> p = Joined /\ disk = Some x.
Proof. destruct p; cbv [read_after_reopen step]; intuition congruence. Qed.
Example prior_cache_can_mask_missing_store_value :
  read_after_reopen Joined None (Some 42) = Some 42.
Proof. reflexivity. Qed.
