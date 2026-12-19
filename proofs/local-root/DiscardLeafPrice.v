(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List Lia.
Import ListNotations.

(* Each previously authenticated span contributes its own surviving slices.
   Never merge adjacent spans that might name different allocations or offsets.
   Rust threads one increasing hole iterator through disjoint spans; filtering
   that iterator at each span end is equivalent to supplying that span's holes. *)
Definition interval := (nat * nat)%type.
Definition covers (row : interval) i := fst row <= i < snd row.

Fixpoint fragments (start stop : nat) (holes : list nat) : list interval :=
  match holes with
  | [] => if start <? stop then [(start, stop)] else []
  | h :: rest =>
      if stop <=? h then (if start <? stop then [(start, stop)] else [])
      else (if start <? h then [(start, h)] else []) ++
           fragments (Nat.max start (S h)) stop rest
  end.

Fixpoint count (start stop : nat) (holes : list nat) : nat :=
  match holes with
  | [] => if start <? stop then 1 else 0
  | h :: rest =>
      if stop <=? h then (if start <? stop then 1 else 0)
      else (if start <? h then 1 else 0) + count (Nat.max start (S h)) stop rest
  end.

Theorem charged_rows_are_emitted_rows holes start stop :
  count start stop holes = length (fragments start stop holes).
Proof.
  revert start. induction holes as [|h rest IH]; intro start; simpl.
  - now destruct (start <? stop).
  - destruct (stop <=? h); [now destruct (start <? stop)|].
    rewrite length_app, <- IH. now destruct (start <? h).
Qed.

(* Neither pricing nor publication may treat a surviving gap as allocated.
   Following holes are at or after this hole (the Rust iterator is sorted). *)
Inductive increasing : list nat -> Prop :=
  | empty_increasing : increasing []
  | prepend_increasing h rest : Forall (Nat.le h) rest -> increasing rest -> increasing (h :: rest).

Lemma single_slice start stop i :
  (exists row, In row (if start <? stop then [(start, stop)] else []) /\ covers row i)
  <-> start <= i < stop.
Proof.
  destruct (start <? stop) eqn:E; simpl.
  - split; [intros [row [[<-|[]] H]]; exact H|intros H; exists (start,stop); split; [now left|exact H]].
  - apply Nat.ltb_ge in E. split; [intros [row [[] _]]|intros H; lia].
Qed.

Theorem fragments_cover_exactly_nonholes holes start stop i :
  increasing holes ->
  (exists row, In row (fragments start stop holes) /\ covers row i)
  <-> start <= i < stop /\ ~ In i holes.
Proof.
  revert start. induction holes as [|h rest IH]; intros start Hinc; simpl.
  - rewrite single_slice. tauto.
  - inversion Hinc as [|? ? Ordered Tail]; subst.
    destruct (stop <=? h) eqn:Outside.
    + apply Nat.leb_le in Outside. rewrite single_slice, Forall_forall in *.
      split; [|tauto]. intros Span. split; [assumption|].
      intros [Equal|InRest]; [lia|specialize (Ordered i InRest); lia].
    + apply Nat.leb_gt in Outside.
      assert (D : (exists row,
                    In row ((if start <? h then [(start,h)] else []) ++ fragments (Nat.max start (S h)) stop rest)
                    /\ covers row i) <->
                 (exists row, In row (if start <? h then [(start,h)] else []) /\ covers row i) \/
                 (exists row, In row (fragments (Nat.max start (S h)) stop rest) /\ covers row i)).
      { setoid_rewrite in_app_iff. firstorder. }
      rewrite D, single_slice, (IH _ Tail), Forall_forall in *.
      split.
      * intros [Left|[Right NoRest]]; split; try lia.
        -- intros [Equal|InRest]; [lia|specialize (Ordered i InRest); lia].
        -- intros [Equal|InRest]; [lia|contradiction].
      * intros [Span NoHole]. destruct (Nat.lt_ge_cases i h) as [Left|Right].
        -- left. lia.
        -- right. assert (i <> h) by (intro E; apply NoHole; now left).
           split; [lia|tauto].
Qed.

Definition row_price rows := if rows =? 0 then 0 else 42 + 72 * rows.

Theorem hole_only_leaf_quote spans holes :
  row_price (fold_right (fun s n => count (fst s) (snd s) holes + n) 0 spans) =
  row_price (length (flat_map (fun s => fragments (fst s) (snd s) holes) spans)).
Proof.
  f_equal. induction spans as [|s rest IH]; simpl; [reflexivity|].
  now rewrite length_app, <- IH, charged_rows_are_emitted_rows.
Qed.

Print Assumptions fragments_cover_exactly_nonholes.
Print Assumptions hole_only_leaf_quote.
