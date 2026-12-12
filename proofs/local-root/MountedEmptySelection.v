(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* The selected filesystem inode names zero content, and retired names only
   nominate reclaim. The Pool still checks both views before release. *)
Record View := view { live : list nat; debt : list nat }.
Definition truncate_zero (selected : View) :=
  view [] (live selected ++ debt selected).
Definition after_truncate (published : bool) selected :=
  if published then truncate_zero selected else selected.
Definition may_release k selected retained :=
  In k (debt selected) /\ ~ In k (live selected) /\ ~ In k retained.

Theorem no_body_for_selected_zero old :
  live (after_truncate true old) = [].
Proof. reflexivity. Qed.
Theorem refused_shrink_keeps_the_old_authority old :
  after_truncate false old = old.
Proof. reflexivity. Qed.
Theorem withdrawn_keys_need_no_replacement_body old k :
  In k (live old) -> In k (debt (after_truncate true old)).
Proof. simpl; intros; apply in_or_app; auto. Qed.
Theorem retained_content_survives_selected_zero old kept k :
  In k kept -> ~ may_release k (after_truncate true old) kept.
Proof. unfold may_release; tauto. Qed.
Print Assumptions no_body_for_selected_zero.
Print Assumptions refused_shrink_keeps_the_old_authority.
Print Assumptions withdrawn_keys_need_no_replacement_body.
Print Assumptions retained_content_survives_selected_zero.
