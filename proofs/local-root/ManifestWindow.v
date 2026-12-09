(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Rows are decoded and checked in sequence. The row check stands for the
   existing wire, geometry, and increasing-index validation. *)
Section Window.
  Context {Row : Type}.
  Variable keep valid : Row -> bool.

  Fixpoint project (rows : list Row) : option (list Row) :=
    match rows with
    | [] => Some []
    | row :: rest =>
        if valid row then
          match project rest with
          | Some chosen => Some (if keep row then row :: chosen else chosen)
          | None => None
          end
        else None
    end.

  Theorem projection_checks_every_row rows :
    project rows =
      if forallb valid rows then Some (filter keep rows) else None.
  Proof.
    induction rows as [|row rest IH]; simpl; [reflexivity|].
    rewrite IH. now destruct (valid row), (forallb valid rest), (keep row).
  Qed.

  Theorem invalid_unselected_row_refuses prefix row suffix :
    valid row = false -> project (prefix ++ row :: suffix) = None.
  Proof.
    intro Invalid. rewrite projection_checks_every_row, forallb_app.
    simpl. now rewrite Invalid, andb_false_r.
  Qed.
End Window.

(* With unique consecutive-range keys the retained rows fit the window,
   including when sparse keys omit positions. *)
Theorem selected_indices_fit_window first last keys :
  NoDup keys ->
  length (filter (fun k => (first <=? k) && (k <? last)) keys) <= last - first.
Proof.
  intro Unique. rewrite <- (length_seq (last - first) first).
  apply NoDup_incl_length; [now apply NoDup_filter |].
  intros k InFilter. apply filter_In in InFilter as [_ Bounds].
  apply andb_true_iff in Bounds as [Lo Hi].
  apply Nat.leb_le in Lo. apply Nat.ltb_lt in Hi. apply in_seq. lia.
Qed.
