(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* The tree cursor defines an ordered suffix. The owner visits a prefix of
   that suffix and advances by visits, even when none qualify for handoff. *)
Section Scan.
  Context {Row : Type}.
  Variable eligible : Row -> bool.

  Definition nominate visit_limit row_limit (suffix : list Row) :=
    firstn row_limit (filter eligible (firstn visit_limit suffix)).

  Theorem nomination_stays_within_both_limits visits wanted suffix :
    length (nominate visits wanted suffix) <= wanted /\
    length (firstn visits suffix) <= visits.
  Proof. unfold nominate. repeat rewrite length_firstn. lia. Qed.

  Theorem nomination_cannot_choose_filtered_row visits wanted suffix row :
    In row (nominate visits wanted suffix) -> eligible row = true.
  Proof.
    unfold nominate. intros selected.
    pose proof (in_or_app (firstn wanted (filter eligible (firstn visits suffix)))
      (skipn wanted (filter eligible (firstn visits suffix))) row (or_introl selected)) as present.
    rewrite firstn_skipn in present. now apply filter_In in present as [_ ?].
  Qed.

  (* A turn ending at its visit limit advances over the rejected prefix.
     The next eligible row is served by a positive follow-up turn. *)
  Theorem filtered_prefix_does_not_hide_next_candidate prefix row tail :
    Forall (fun item => eligible item = false) prefix -> eligible row = true ->
    nominate (length prefix) 1 (prefix ++ row :: tail) = [] /\
    nominate 1 1 (skipn (length prefix) (prefix ++ row :: tail)) = [row].
  Proof.
    intros rejected included. unfold nominate.
    rewrite firstn_app, firstn_all, Nat.sub_diag, app_nil_r, skipn_app,
      skipn_all, Nat.sub_diag. simpl. rewrite included.
    induction rejected; simpl; [auto|]. rewrite H. exact IHrejected.
  Qed.
End Scan.

Print Assumptions nomination_stays_within_both_limits.
Print Assumptions nomination_cannot_choose_filtered_row.
Print Assumptions filtered_prefix_does_not_hide_next_candidate.
