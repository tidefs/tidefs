(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Each pinned position independently returns only its selected object.
   Refusal includes I/O errors, short transfers and disagreeing receipt,
   birth, digest, or length. Preserve order when collecting the results. *)
Section Scatter.
Context {Object : Type}.
Variable observe : Object -> option Object.
Hypothesis observed_exact : forall selected read, observe selected = Some read -> read = selected.

Fixpoint read_batch (selected : list Object) : option (list Object) :=
  match selected with
  | [] => Some []
  | first :: rest =>
      match observe first, read_batch rest with
      | Some verified, Some remaining => Some (verified :: remaining)
      | _, _ => None
      end
  end.

Theorem complete_batch_has_exact_ordinals selected verified :
  read_batch selected = Some verified ->
  forall ordinal, nth_error verified ordinal = nth_error selected ordinal.
Proof.
  revert verified. induction selected as [|a rest IH]; simpl; intros verified H.
  - now injection H as <-.
  - destruct (observe a) as [v|] eqn:E, (read_batch rest) as [r|] eqn:S;
      try discriminate.
    assert (V : v = a) by exact (observed_exact _ _ E).
    subst v. inversion H; subst verified.
    intros [|i]; simpl; [reflexivity|]. apply IH. reflexivity.
Qed.

Theorem no_reply_if_any_selected_object_refuses selected bad :
  In bad selected -> observe bad = None -> read_batch selected = None.
Proof.
  induction selected as [|a rest IH]; simpl; [contradiction|].
  intros [<-|H] E.
  - now rewrite E.
  - rewrite (IH H E). now destruct (observe a).
Qed.
End Scatter.

Print Assumptions complete_batch_has_exact_ordinals.
Print Assumptions no_reply_if_any_selected_object_refuses.
