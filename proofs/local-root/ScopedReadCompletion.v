(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Lia.
Import ListNotations.

(* One already-admitted ticket with a unique, non-reused identity. Fold the
   owner incarnation into ticket lookup and the inode incarnation into file.
   This model assumes typed mutations describe all of their effects. *)
Record scope := Scope { dataset : nat; file : nat; low : nat; high : nat }.

Definition valid s := low s <? high s.
Definition same_file a b := (dataset a =? dataset b) && (file a =? file b).
Definition overlaps a b := (low a <? high b) && (low b <? high a).

Inductive change :=
| Dirty : scope -> change
| FileShape : scope -> change
| Unscoped : change.

Definition revokes s c :=
  match c with
  | Dirty w => negb (valid w) || (same_file s w && overlaps s w)
  | FileShape w => same_file s w
  | Unscoped => true
  end.

Definition after_change s live c := live && negb (revokes s c).
Definition after_changes s live changes := fold_left (after_change s) changes live.

(* The owner serializes check-and-enqueue with mutation visibility. This is
   the linearization point, not observation of bytes by the application.
   Full queues must refuse or retry, not mint a permit for later use. *)
Definition enqueue live verified pinned room := live && verified && pinned && room.

Theorem enqueue_requires_all live verified pinned room :
  enqueue live verified pinned room = true ->
  live = true /\ verified = true /\ pinned = true /\ room = true.
Proof. unfold enqueue; now repeat rewrite andb_true_iff; intuition. Qed.

Theorem dirty_byte_revokes s w byte :
  dataset s = dataset w -> file s = file w ->
  low s <= byte < high s -> low w <= byte < high w ->
  after_change s true (Dirty w) = false.
Proof.
  intros D F S W. unfold after_change, revokes, valid, same_file, overlaps.
  assert ((low w <? high w) = true) as Wv by (apply Nat.ltb_lt; lia).
  assert ((low s <? high w) = true) as Sw by (apply Nat.ltb_lt; lia).
  assert ((low w <? high s) = true) as Ws by (apply Nat.ltb_lt; lia).
  now rewrite D, F, !Nat.eqb_refl, Wv, Sw, Ws.
Qed.

Theorem unrelated_dirty_preserves s w :
  valid w = true ->
  (dataset s <> dataset w \/ file s <> file w \/
   high s <= low w \/ high w <= low s) ->
  after_change s true (Dirty w) = true.
Proof.
  intros W [D | [F | [R | L]]]; unfold after_change, revokes, same_file, overlaps;
    rewrite W; simpl.
  - apply Nat.eqb_neq in D. now rewrite D.
  - apply Nat.eqb_neq in F. now rewrite F, andb_false_r.
  - apply Nat.ltb_ge in R. now rewrite R, !andb_false_r.
  - apply Nat.ltb_ge in L. now rewrite L, andb_false_r.
Qed.

Theorem shape_change_revokes_same_file s w :
  dataset s = dataset w -> file s = file w ->
  after_change s true (FileShape w) = false.
Proof.
  intros D F. unfold after_change, revokes, same_file.
  now rewrite D, F, !Nat.eqb_refl.
Qed.

Theorem invalid_span_and_unscoped_change_revoke s w :
  valid w = false ->
  after_change s true (Dirty w) = false /\ after_change s true Unscoped = false.
Proof. intro W. unfold after_change, revokes. now rewrite W. Qed.

Theorem withdrawn_ticket_stays_withdrawn s changes :
  after_changes s false changes = false.
Proof. induction changes; [reflexivity|exact IHchanges]. Qed.

Theorem unrelated_changes_preserve_ticket s changes :
  Forall (fun c => revokes s c = false) changes -> after_changes s true changes = true.
Proof.
  induction 1 as [|c rest Safe _ IH]; [reflexivity|].
  change (after_changes s (after_change s true c) rest = true).
  unfold after_change. now rewrite Safe.
Qed.

Theorem no_reply_after_revocation s before c later :
  revokes s c = true ->
  enqueue (after_changes s true (before ++ c :: later)) true true true = false.
Proof.
  intro Revoked. unfold after_changes at 1. rewrite fold_left_app.
  change (enqueue (after_changes s (after_change s (after_changes s true before) c) later)
    true true true = false).
  unfold after_change at 1. rewrite Revoked. simpl.
  rewrite andb_false_r, withdrawn_ticket_stays_withdrawn. reflexivity.
Qed.

(* A successful enqueue consumes the same ticket in the serialized step.
   No successful enqueue occurs on a full queue, even with exact bytes. *)
Definition enqueue_once live verified pinned room :=
  if enqueue live verified pinned room then (false, true) else (live, false).

Theorem one_enqueue_per_ticket live verified pinned room verified' pinned' room' :
  snd (enqueue_once live verified pinned room) = true ->
  snd (enqueue_once (fst (enqueue_once live verified pinned room))
     verified' pinned' room') = false.
Proof.
  unfold enqueue_once at 1 3. destruct (enqueue live verified pinned room);
    intro H; [reflexivity|discriminate].
Qed.

Theorem full_queue_enqueues_nothing live verified pinned :
  enqueue_once live verified pinned false = (live, false).
Proof. unfold enqueue_once, enqueue. now rewrite andb_false_r. Qed.

(* An earlier predicate result cannot be reused as a permit. The unchecked
   sender would still hold true after the owner has revoked its ticket. *)
Example split_check_has_a_stale_reply_window :
  let s := Scope 1 1 0 128 in
  let permit := enqueue true true true true in
  permit = true /\ enqueue (after_change s true (Dirty (Scope 1 1 127 129))) true true true = false.
Proof. split; reflexivity. Qed.
