(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List.
Import ListNotations.

(* One verified chunk supplies bytes for its own slot. A hole (including
   a missing row) has no source bytes to copy. Remapping may change only
   storage identity. The caller must establish the exact signed source and
   receipt, and the encoder must preserve the abstract bytes. *)
Record row := { location : nat; bytes : list nat }.
Definition layout := list (option row).
Fixpoint remap (rows : layout) (index destination : nat) : option layout :=
  match rows, index with
  | Some old :: tail, 0 => Some (Some {| location := destination; bytes := bytes old |} :: tail)
  | _ :: _, 0 => None
  | head :: tail, S i => option_map (cons head) (remap tail i destination)
  | [], _ => None
  end.

Definition logical (rows : layout) := map (option_map bytes) rows.

Theorem remap_preserves_data_and_holes rows index destination next :
  remap rows index destination = Some next -> logical rows = logical next.
Proof.
  revert index next. induction rows as [|[head|] tail IH]; intros [|i] next H;
    simpl in H; try discriminate; try (inversion H; reflexivity);
    destruct (remap tail i destination) as [changed|] eqn:E; simpl in H; try discriminate;
    inversion H; subst; simpl; f_equal; eapply IH; exact E.
Qed.

Theorem missing_or_hole_cannot_be_remapped rows index destination :
  nth_error rows index = None \/ nth_error rows index = Some None ->
  remap rows index destination = None.
Proof.
  revert index. induction rows as [|[head|] tail IH]; intros [|i] H; simpl in *;
    try reflexivity; try (destruct H; discriminate);
    now rewrite (IH i H).
Qed.

Print Assumptions remap_preserves_data_and_holes.
Print Assumptions missing_or_hole_cannot_be_remapped.
