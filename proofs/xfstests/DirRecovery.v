(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool List.
Import ListNotations.

(* One already-persisted parent with two distinct names and only additions in
   its replay log. Entries are bindings, not contributions to an inode size. *)
Inductive name := Foo | Bar.
Definition entries := (option nat * option nat)%type.
Definition get (e : entries) n := match n with Foo => fst e | Bar => snd e end.
Definition set (e : entries) n (v : option nat) : entries :=
  match n with Foo => (v, snd e) | Bar => (fst e, v) end.
Definition overlay_one (old new : option nat) := match new with Some _ => new | None => old end.
Definition replay (base log : entries) : entries :=
  (overlay_one (fst base) (fst log), overlay_one (snd base) (snd log)).

Theorem replay_exact base log n :
  get (replay base log) n = overlay_one (get base n) (get log n).
Proof. now destruct n. Qed.

Theorem duplicate_replay_does_not_accumulate base log :
  replay (replay base log) log = replay base log.
Proof. destruct base, log as [[f|] [b|]]; reflexivity. Qed.

(* The acknowledged fsync case. Loss of the owner discards the live
   namespace as an input to replay. Before receipt no such guarantee is made. *)
Definition checkpoint (first : nat) : entries := (Some first, None).
Definition synced_log (first second : nat) : entries := (Some first, Some second).
(* Before a receipt the model admits either durable image; it does not
   assert that fsync is required for a write to happen to survive. *)
Inductive recovery first second : bool -> entries -> Prop :=
  | Baseline : recovery first second false (checkpoint first)
  | Replayed ack : recovery first second ack
      (replay (checkpoint first) (synced_log first second)).
Definition expected first second := replay (checkpoint first) (synced_log first second).

Theorem acknowledged_recovery_exact first second actual :
  recovery first second true actual <-> actual = expected first second.
Proof. split; [inversion 1; reflexivity | intros ->; constructor]. Qed.

Theorem prior_checkpoint_survives first second ack actual :
  recovery first second ack actual -> get actual Foo = Some first.
Proof. inversion 1; reflexivity. Qed.

Theorem pinned_replay first second : expected first second = (Some first, Some second).
Proof. reflexivity. Qed.

Definition unlink e n := set e n None.
Definition may_rmdir (e : entries) : bool :=
  match e with (None, None) => true | _ => false end.

Theorem rmdir_exact e : may_rmdir e = true <-> e = (None, None).
Proof. destruct e as [[f|] [b|]]; simpl; split; congruence. Qed.

Theorem remove_both_then_rmdir e : may_rmdir (unlink (unlink e Foo) Bar) = true.
Proof. now destruct e. Qed.

(* The companion requires typed regular-file identities at reopen, an exact
   name enumeration (two members), and receipts for both unlinks and rmdir. *)
Definition accept first second (actual : entries) seen removed : bool :=
  match actual with
  | (Some f, Some b) => (first =? f) && (second =? b) && (seen =? 2) && removed
  | _ => false
  end.

Theorem accept_exact first second actual seen removed :
  accept first second actual seen removed = true <->
  actual = expected first second /\ seen = 2 /\ removed = true.
Proof.
  rewrite pinned_replay. destruct actual as [[f|] [b|]];
    cbn [accept]; try (split; intuition discriminate).
  rewrite !andb_true_iff, !Nat.eqb_eq. split.
  - intros [[[-> ->] ->] ->]; auto.
  - intros [H [-> ->]]; inversion H; auto.
Qed.
