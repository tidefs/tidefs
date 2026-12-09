(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* A run is named by its selected mapping page. The caller checks its logical
   bounds and frame bounds. Offsets below are measured in verification units,
   not bytes. This models aligned replacement, not partial-sector I/O. *)
Section Mapping.
  Context {Frame Grant Value : Type}.
  Inductive backing := Hole | Unwritten (owner : Grant) | Stored (frame : Frame) (first : nat).
  Definition skip (r : backing) (n : nat) :=
    match r with Stored f k => Stored f (k + n) | other => other end.
  Variable verify : Frame -> nat -> option Value.
  Inductive observation := Zero | Bytes (v : Value) | Unreadable.
  Definition read (r : backing) (i : nat) :=
    match r with
    | Stored f k => match verify f (k+i) with Some v => Bytes v | None => Unreadable end
    | _ => Zero
    end.

  (* Split one predecessor at [lo, hi). Offset zero in the suffix must
     still designate unit hi of the same predecessor, not unit zero. *)
  Definition at_unit (old replacement : backing) (lo hi i : nat) :=
    if i <? lo then (old, i) else if i <? hi then (replacement, i-lo)
    else (skip old hi, i-hi).
  Definition observe (slot : backing * nat) := read (fst slot) (snd slot).

  Theorem surviving_slices_read_exactly old replacement lo hi i :
    lo <= hi -> (i < lo \/ hi <= i) ->
    observe (at_unit old replacement lo hi i) = read old i.
  Proof.
    intros Ordered Outside. unfold at_unit. destruct (i <? lo) eqn:L; [reflexivity|].
    apply Nat.ltb_ge in L. assert (H : hi <= i) by lia. apply Nat.ltb_ge in H.
    rewrite H. destruct old; cbn [skip observe fst snd read]; try reflexivity.
    now replace (first + hi + (i-hi)) with (first+i) by lia.
  Qed.
  Theorem inside_reads_only_replacement old replacement lo hi i :
    lo <= i < hi -> observe (at_unit old replacement lo hi i) = read replacement (i-lo).
  Proof. intros [L H]. apply Nat.ltb_ge in L. apply Nat.ltb_lt in H.
    unfold at_unit. now rewrite L, H. Qed.
  Corollary damaged_replacement_is_not_a_hole old f k lo hi i :
    lo <= i < hi -> verify f (k+(i-lo)) = None ->
    observe (at_unit old (Stored f k) lo hi i) = Unreadable.
  Proof. intros InRange Bad. rewrite inside_reads_only_replacement by exact InRange.
    cbn [read]. now rewrite Bad. Qed.
  Theorem split_preserves_unspent_grant owner replacement lo hi i :
    hi <= i -> lo <= hi -> fst (at_unit (Unwritten owner) replacement lo hi i) = Unwritten owner.
  Proof. intros H L. unfold at_unit. assert (G : lo <= i) by lia.
    apply Nat.ltb_ge in H, G. now rewrite H, G. Qed.
End Mapping.

(* With one grant, in one member's usable space, separate permanent growth
   from the peak space for safely selecting and retiring a predecessor. The
   latter may be reused only after verified retirement, never on a promise. *)
Definition funded (available remaining per_unit workspace : nat) :=
  remaining * per_unit + workspace <= available.
Theorem conversion_preserves_funding available remaining per_unit workspace permanent :
  funded available (S remaining) per_unit workspace -> permanent <= per_unit ->
  funded (available-permanent) remaining per_unit workspace.
Proof. unfold funded. cbn. lia. Qed.
Theorem no_room_for_staging remaining per_unit workspace :
  0 < workspace -> ~ funded (remaining * per_unit) remaining per_unit workspace.
Proof. unfold funded. lia. Qed.
