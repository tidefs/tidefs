(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool ZArith Lia.
Import ListNotations.
Local Open Scope Z_scope.

(* Finite byte projection of an exact extent index. In the runtime ranges
   compress runs of these states; Pending and Data share the same charge.
   EOF and the Pool's physical allocation are separate authorities. *)
Inductive kind := Hole | Unwritten | Pending | Data.
Definition charged k : Z * Z :=
  match k with Hole => (0,0) | Unwritten => (0,1) | _ => (1,0) end.
Definition plus (a b : Z * Z) := (fst a + fst b, snd a + snd b).
Definition minus (a b : Z * Z) := (fst a - fst b, snd a - snd b).
Fixpoint total cells :=
  match cells with [] => (0,0) | k :: ks => plus (charged k) (total ks) end.

(* Transition plans carry a range edit and its counter change together.
   Positions outside the finite witness are fixed holes, not implicit data. *)
Fixpoint edit (op : nat -> kind -> kind) (offset : nat) cells :=
  match cells with [] => [] | k :: ks => op offset k :: edit op (S offset) ks end.
Fixpoint delta (op : nat -> kind -> kind) (offset : nat) cells :=
  match cells with [] => (0,0) | k :: ks =>
    plus (minus (charged (op offset k)) (charged k)) (delta op (S offset) ks) end.
Definition transition admitted op cells := if admitted : bool then edit op 0%nat cells else cells.
Definition charge_change admitted op cells := if admitted : bool then delta op 0%nat cells else (0,0).

Lemma edit_charge op offset cells :
  plus (total cells) (delta op offset cells) = total (edit op offset cells).
Proof.
  revert offset. induction cells as [|k ks IH]; intros offset; [reflexivity|].
  specialize (IH (S offset)). cbn [delta edit total] in *.
  unfold plus, minus in *. destruct (charged k), (charged (op offset k)),
    (total ks), (delta op (S offset) ks), (total (edit op (S offset) ks)).
  simpl in *. injection IH as A B. f_equal; lia.
Qed.

Theorem charged_transition admitted op cells :
  plus (total cells) (charge_change admitted op cells) = total (transition admitted op cells).
Proof.
  destruct admitted; [apply edit_charge|]. unfold charge_change, transition, plus.
  destruct (total cells); simpl; f_equal; lia.
Qed.

Theorem refused_edit op cells : transition false op cells = cells /\ charge_change false op cells = (0,0).
Proof. now split. Qed.

Theorem total_nonnegative cells : 0 <= fst (total cells) /\ 0 <= snd (total cells).
Proof.
  induction cells as [|k ks [A B]]; [now simpl|].
  destruct k; cbn [total charged plus fst snd]; lia.
Qed.

Definition range (off len : nat) (inside : kind -> kind) i k :=
  if ((off <=? i)%nat && (i <? off+len)%nat)%bool then inside k else k.
Definition reserve k := match k with Hole => Unwritten | _ => k end.
Definition finish k := match k with Pending => Data | _ => k end.
Theorem finalizing_changes_neither_counter off len start cells :
  delta (range off len finish) start cells = (0,0).
Proof.
  revert start. induction cells as [|k ks IH]; intro start; [reflexivity|].
  cbn [delta]. rewrite IH. unfold range. destruct ((off <=? start)%nat && (start <? off+len)%nat)%bool;
    destruct k; reflexivity.
Qed.

(* One silent lost edit makes the reservation eligible for release again.
   Six pre-existing fragments, then a write in the middle of the first one;
   a successful edit preserves both unwritten sides. *)
Definition witness := [Unwritten; Unwritten; Unwritten; Hole; Data; Hole; Data;
                        Hole; Data; Hole; Data; Hole; Data].
Definition overwrite := range 1 1 (fun _ => Pending).
Example both_sides_survive : transition true overwrite witness =
  [Unwritten; Pending; Unwritten; Hole; Data; Hole; Data; Hole; Data; Hole; Data; Hole; Data].
Proof. reflexivity. Qed.
Example silent_loss_can_underflow :
  let surviving := transition false overwrite witness in
  let charged_twice := plus (total witness) (charge_change true overwrite witness) in
  snd (plus charged_twice (charge_change true (range 0 3 (fun _ => Hole)) surviving)) = -1.
Proof. reflexivity. Qed.

(* Copy into a destination with zero EOF: its old bytes are holes or
   unwritten. Only materialized source ranges replace that reservation.
   Physical Pool admission prices the copy independently. *)
Definition copy_materialized (materialized : nat -> bool) i old :=
  if materialized i then Pending else old.

Theorem sparse_copy_keeps_unwritten_elsewhere materialized i old :
  materialized i = false -> copy_materialized materialized i old = old.
Proof. now intros H; unfold copy_materialized; rewrite H. Qed.

Fixpoint copy_counts (materialized : nat -> bool) i cells : Z * Z :=
  match cells with
  | [] => (0,0)
  | k :: ks =>
    let (data, reserved) := copy_counts materialized (S i) ks in
    if materialized i then (1 + data, snd (charged k) + reserved)
    else (data, reserved)
  end.

Theorem copy_converts_only_overlapping_reservations materialized i cells :
  Forall (fun k => k = Hole \/ k = Unwritten) cells ->
  let (materialized_bytes, credit) := copy_counts materialized i cells in
  delta (copy_materialized materialized) i cells = (materialized_bytes, - credit)
  /\ 0 <= credit <= materialized_bytes.
Proof.
  intro Empty. revert i. induction Empty as [|k ks [HoleCase|ReserveCase] Rest IH]; intro i;
    try (cbn; intuition lia).
  all: specialize (IH (S i)); cbn [delta copy_counts];
    destruct (copy_counts materialized (S i) ks) as [data reserved];
    destruct IH as [Delta Credit]; rewrite Delta;
    unfold copy_materialized; destruct (materialized i); subst k.
  all: split; [unfold plus, minus; cbn [charged fst snd]; f_equal; lia | cbn [charged snd]; lia].
Qed.

Definition admit_copy (physical : bool) available data credit :=
  (physical && (data - credit <=? available))%bool.

Theorem fully_reserved_copy_needs_no_new_logical_bytes physical data :
  admit_copy physical 0 data data = physical.
Proof. unfold admit_copy. replace (data - data) with 0 by lia; now destruct physical. Qed.

Theorem credit_cannot_override_physical_refusal available data credit :
  admit_copy false available data credit = false.
Proof. reflexivity. Qed.

Print Assumptions copy_converts_only_overlapping_reservations.
Print Assumptions fully_reserved_copy_needs_no_new_logical_bytes.
Print Assumptions credit_cannot_override_physical_refusal.
