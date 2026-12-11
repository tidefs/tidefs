(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Lia.
(* A native row stores bytes at (index, offset), and every absent row
   reads as zero. Only the empty map may choose a new grain. *)
Definition read_at (rows : nat -> nat -> option nat) grain pos :=
  match rows (pos / grain) (pos mod grain) with Some b => b | None => 0 end.
Theorem empty_regrain old new pos :
  read_at (fun _ _ => None) old pos = read_at (fun _ _ => None) new pos.
Proof. reflexivity. Qed.
Theorem native_byte_position grain pos : grain <> 0 ->
  (pos / grain) * grain + pos mod grain = pos.
Proof. intros H. rewrite Nat.mul_comm. symmetry. apply Nat.div_mod; assumption. Qed.
(* All quantities below are framed member bytes, not logical bytes. *)
Theorem paid_conversion_leaves_peer width stop reserve writer peer :
  stop + reserve + writer + peer <= width ->
  peer <= width - stop - reserve - writer.
Proof. lia. Qed.

(* Finite content capacity charges an allocated row once at its native
   width, including a partial final row. A hole allocates no row. *)
Fixpoint occupied_charge (grain : nat) (rows : nat) :=
  match rows with 0 => 0 | S n => grain + occupied_charge grain n end.
Theorem split_native_charge grain factor rows :
  occupied_charge (factor * grain) rows = occupied_charge grain (rows * factor).
Proof.
  assert (charge : forall g n, occupied_charge g n = n * g).
  { intros g n; induction n; simpl; lia. }
  rewrite !charge. apply Nat.mul_assoc.
Qed.

(* A sibling keeps its selected grant even if it has an unpublished release.
   If it has grown, cover its live grant instead. The local writer can use
   only its own converted bytes; moving records grants no additional credit. *)
Theorem selected_peer_plus_growth selected live :
  selected + (live - selected) = Nat.max selected live.
Proof. lia. Qed.
Theorem other_dataset_survives_conversion width writer local selected live :
  writer + local + selected + (live - selected) <= width ->
  Nat.max selected live <= width - writer - local.
Proof. lia. Qed.

(* Carving a whole record from the front of a predecessor-free interval
   leaves its unused suffix disjoint. Both stay on the same side of the
   selected window. This is placement safety, not a proof of finding a fit. *)
Theorem carve_outside_window start stop width window_start window_end :
  start + width <= stop -> (stop <= window_start \/ window_end <= start) ->
  (start + width <= window_start \/ window_end <= start) /\
  (stop <= window_start \/ window_end <= start + width).
Proof. lia. Qed.

(* Before admitting another volume edit, leave the file frames and room for
   one bounded relocation. No credit for a future retirement is included.
   This is a byte bound; it does not assert that a disjoint window exists. *)
Definition conversion_workspace (unwritten copy_limit : nat) := Nat.min unwritten copy_limit.
Theorem volume_growth_leaves_conversion_workspace free pending edit frames unwritten limit n :
  pending + edit + frames + conversion_workspace unwritten limit <= free ->
  n <= unwritten -> n <= limit -> pending + edit + frames + n <= free.
Proof. unfold conversion_workspace; lia. Qed.
Theorem conversion_workspace_without_grants limit : conversion_workspace 0 limit = 0.
Proof. reflexivity. Qed.

(* A two-copy write spends its whole frame on each member. Space on one
   cannot pay the other's debt, even when the member sizes differ. *)
Theorem mirrored_volume_growth_leaves_workspace left right pending edit frames unwritten limit n :
  pending + edit + frames + conversion_workspace unwritten limit <= Nat.min left right ->
  n <= unwritten -> n <= limit ->
  pending + edit + frames + n <= left /\ pending + edit + frames + n <= right.
Proof. unfold conversion_workspace; lia. Qed.

(* The extent map records a reservation; writeback records pending file data.
   At any offset, reserving a hole leaves prior dirty data alone, even if a
   larger fallocate request spans both a hole and a buffered write. *)
Inductive range_update := reserve_hole | write_data (first last : nat).
Fixpoint pending_at (p : nat) (updates : list range_update) (dirty : bool) :=
  match updates with
  | nil => dirty
  | cons reserve_hole rest => pending_at p rest dirty
  | cons (write_data lo hi) rest =>
      pending_at p rest (orb dirty (andb (lo <=? p) (p <? hi)))
  end.
Theorem only_payload_creates_writeback p updates dirty :
  pending_at p updates dirty =
  orb dirty (List.existsb (fun u => match u with
    | reserve_hole => false | write_data lo hi => (lo <=? p) && (p <? hi) end)%bool updates).
Proof.
  revert dirty. induction updates as [|[|lo hi] rest IH]; intro dirty; simpl.
  - now destruct dirty.
  - apply IH.
  - rewrite IH. now destruct dirty, (lo <=? p), (p <? hi).
Qed.
Print Assumptions only_payload_creates_writeback.
