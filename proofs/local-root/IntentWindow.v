(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Lia.
Import ListNotations.

(* Absolute, nonwrapping positions. Physical space is bounded: the slot
   at [seq mod capacity] is rewritten only after all recovery choices
   have checkpointed the operation that used to occupy that slot. *)
Definition room (low next capacity : nat) :=
  (0 <? capacity) && (low <=? next) && (next - low <? capacity).

Lemma reserve_window low next capacity : room low next capacity = true <->
  0 < capacity /\ low <= next /\ next < low + capacity.
Proof. unfold room. rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le. lia. Qed.

Lemma write_preserves_live_slots low next capacity seq :
  room low next capacity = true -> low <= seq < next ->
  seq mod capacity <> next mod capacity.
Proof.
  rewrite reserve_window. intros [C [L H]] InWindow Equal.
  pose proof (Nat.div_mod seq capacity ltac:(lia)) as A.
  pose proof (Nat.div_mod next capacity ltac:(lia)) as B.
  rewrite Equal in A. destruct (Nat.lt_trichotomy (next / capacity) (seq / capacity)) as [D|[D|D]].
  - assert (capacity * (next / capacity) + capacity <= capacity * (seq / capacity)).
    { replace (capacity * (next / capacity) + capacity) with (capacity * S (next / capacity)) by lia.
      apply Nat.mul_le_mono_l. lia. }
    lia.
  - rewrite D in B. lia.
  - assert (capacity * (seq / capacity) + capacity <= capacity * (next / capacity)).
    { replace (capacity * (seq / capacity) + capacity) with (capacity * S (seq / capacity)) by lia.
      apply Nat.mul_le_mono_l. lia. }
    lia.
Qed.

Section Replay.
Context {State Write : Type} (apply_write : State -> Write -> State).
Definition apply_all := fold_left apply_write.

(* The recovered root's checkpoint accounts for exactly the prefix before c.
   The readable log retains the tail after low. Nothing may be trimmed based
   solely on the latest root: any still-selectable checkpoint must be >= low. *)
Definition restart start (log : list Write) low c :=
  apply_all (skipn (c - low) (skipn low log)) (apply_all (firstn c log) start).

Theorem restart_exact start log low c : low <= c ->
  restart start log low c = apply_all log start.
Proof.
  intros H. unfold restart, apply_all. rewrite skipn_skipn.
  replace (c - low + low) with c by lia.
  rewrite <- (fold_left_app apply_write (firstn c log) (skipn c log) start).
  now rewrite firstn_skipn.
Qed.

(* Crash can preserve an entire unacknowledged batch, but must preserve
   every acknowledged one. Recovery has the same result regardless of where
   any retained checkpoint split that stable prefix. *)
Theorem ack_survives start log low checkpoint ack stable :
  low <= checkpoint -> checkpoint <= stable -> ack <= stable -> stable <= length log ->
  restart start (firstn stable log) low checkpoint =
  apply_all (skipn ack (firstn stable log)) (apply_all (firstn ack log) start).
Proof.
  intros L C A N. rewrite (restart_exact start (firstn stable log) low checkpoint L).
  unfold apply_all. rewrite <- (fold_left_app apply_write (firstn ack log) (skipn ack (firstn stable log)) start).
  rewrite <- (firstn_skipn ack (firstn stable log)) at 1.
  rewrite firstn_firstn. replace (Nat.min ack stable) with ack by lia. reflexivity.
Qed.

(* Checkpointing over the same stable prefix is idempotent on ordered data
   writes, including overlapping writes. This does not assume an individual
   write commutes with another or is idempotent in the wrong sequence. *)
Theorem restart_after_checkpoint start log low c next :
  low <= c -> c <= next -> next <= length log ->
  restart start log low c = restart start log low next.
Proof. intros. now rewrite !restart_exact by lia. Qed.
End Replay.

(* An exact serial check rejects old content in the right physical slot.
   The owner also authenticates member, epoch, binding, payload and framing. *)
Definition eligible (expected serial : nat) (authentic : bool) :=
  authentic && (serial =? expected).

Theorem eligible_exact expected serial authentic : eligible expected serial authentic = true <->
  authentic = true /\ serial = expected.
Proof. unfold eligible. now rewrite andb_true_iff, Nat.eqb_eq. Qed.

Definition may_ack written synced exact : bool := written && synced && exact.
Theorem may_ack_exact w s e : may_ack w s e = true <-> w = true /\ s = true /\ e = true.
Proof. unfold may_ack. rewrite !andb_true_iff. tauto. Qed.
