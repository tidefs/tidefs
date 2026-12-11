(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

Inductive Kind := Hole | Unwritten | Pending | Data.
Record Extent := extent { first : nat; last : nat; kind : Kind }.
Definition width e := last e - first e.
Definition clipped hi e := min hi (last e) - first e.
Definition charged e := match kind e with Hole => 0 | _ => width e end.
Definition from_rows hi e :=
  match kind e with Pending | Data => clipped hi e | _ => 0 end.
Definition from_reservations hi e :=
  match kind e with Unwritten => clipped hi e | _ => 0 end.
Definition sum (f : Extent -> nat) rows := fold_right (fun e n => f e + n) 0 rows.

(* The map already maintains the full-range charge at its active header.
   hi is the largest representable end, not the inode's logical EOF. *)
Theorem full_range_charge hi rows :
  Forall (fun e => last e <= hi) rows ->
  sum charged rows = sum (from_rows hi) rows + sum (from_reservations hi) rows.
Proof.
  intros H. induction H as [| e rows E H IH]; [reflexivity|].
  change (charged e + sum charged rows =
    (from_rows hi e + sum (from_rows hi) rows) +
    (from_reservations hi e + sum (from_reservations hi) rows)).
  assert (Head : charged e = from_rows hi e + from_reservations hi e).
  { unfold charged, from_rows, from_reservations, clipped, width.
    rewrite Nat.min_r by exact E. destruct (kind e); lia. }
  rewrite Head, IH. lia.
Qed.

Definition blocks n := (n + 511) / 512.
Theorem header_returns_same_blocks hi rows header :
  Forall (fun e => last e <= hi) rows -> header = sum charged rows ->
  blocks header = blocks (sum (from_rows hi) rows + sum (from_reservations hi) rows).
Proof. intros H ->. now rewrite (full_range_charge hi rows H). Qed.

(* An exact bound follows from the map's ordered, non-overlapping rows.
   In particular the runtime sum of allocating lengths need not saturate. *)
Inductive ordered_below hi : nat -> list Extent -> Prop :=
| end_rows lo : lo <= hi -> ordered_below hi lo []
| next_row lo e rows : lo <= first e -> first e <= last e ->
    ordered_below hi (last e) rows -> ordered_below hi lo (e :: rows).

Theorem charged_bytes_fit hi lo rows : ordered_below hi lo rows ->
  sum charged rows + lo <= hi.
Proof.
  intros H. induction H; [simpl; lia|].
  change (charged e + sum charged rows + lo <= hi).
  assert (C : charged e <= last e - first e).
  { unfold charged, width. destruct (kind e); lia. }
  lia.
Qed.

Print Assumptions header_returns_same_blocks.
Print Assumptions charged_bytes_fit.
