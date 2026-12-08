(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* The existing topology/lifecycle selector chooses a copy for a path or
   excludes the path. This model checks only the projection of that choice. *)
Section Views.
  Context {copy entry offset : Type}.
  Variables to_entry : copy -> entry.
  Variables to_offset : copy -> offset.

  Definition views (selected : option copy) :=
    (option_map to_entry selected, option_map to_offset selected).

  Theorem selected_entry_and_offset_use_one_copy selected e o :
    views selected = (Some e, Some o) ->
    exists c, selected = Some c /\ e = to_entry c /\ o = to_offset c.
  Proof.
    destruct selected as [c|]; simpl; [|discriminate].
    intros [= <- <-]. now exists c.
  Qed.

  Theorem omitted_member_gets_neither_projection : views None = (None, None).
  Proof. reflexivity. Qed.
End Views.
