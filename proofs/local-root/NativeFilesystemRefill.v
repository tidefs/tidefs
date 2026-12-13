(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia List.
Require Import NativeNamedRetirement.
Import ListNotations.

(* The carrier must supply complete, authenticated protection and exact
   object/receipt nominations. Physical staging and selection are the raw
   span protocol's responsibility; credits do not establish protection. *)
Section Refill.
  Variables (nominated exact selected predecessor other : pair -> bool).
  Variable complete : bool.
  Definition protected p := selected p || predecessor p || other p.
  Definition retain activated p := checkpoint nominated exact protected complete p activated.
  Definition successor old := filter (retain true) old.

  Definition affordable slots free used quoted :=
    (used + quoted <=? slots) && (0 <? free).
  Definition resume (first second : bool) slots free old quoted :=
    first && second && affordable slots free (length (successor old)) quoted.

  Theorem selected_and_predecessor_survive old p :
    In p old -> (selected p = true \/ predecessor p = true \/ other p = true) ->
    In p (successor old).
  Proof.
    intros H P. apply filter_In. split; [exact H|].
    unfold retain. apply projected_pair_remains_with_any_protection.
    unfold protected. destruct P as [-> | [-> | ->]];
      now repeat rewrite orb_true_r.
  Qed.

  Theorem partial_scan_preserves_inventory old :
    complete = false -> successor old = old.
  Proof.
    intro C. unfold successor. induction old as [|p tail IH]; [reflexivity|].
    simpl. unfold retain at 1. rewrite incomplete_scan_keeps_every_pair by exact C.
    now rewrite IH.
  Qed.

  Theorem removal_releases_exact_slots old :
    length (successor old) + length (filter (fun p => negb (retain true p)) old) = length old.
  Proof.
    unfold successor. induction old as [|p tail IH]; [reflexivity|].
    simpl. destruct (retain true p); simpl; lia.
  Qed.

  Theorem no_retry_without_both_copies_and_quote first second slots free old quoted :
    resume first second slots free old quoted = true ->
    first = true /\ second = true /\
    length (successor old) + quoted <= slots /\ 0 < free.
  Proof.
    unfold resume, affordable. rewrite !andb_true_iff, Nat.leb_le, Nat.ltb_lt. tauto.
  Qed.
End Refill.

Print Assumptions selected_and_predecessor_survive.
Print Assumptions partial_scan_preserves_inventory.
Print Assumptions removal_releases_exact_slots.
Print Assumptions no_retry_without_both_copies_and_quote.
