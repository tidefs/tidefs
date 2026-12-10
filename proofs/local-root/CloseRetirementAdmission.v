(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

(* One selected append window under the same mutable owner. The Store's
   free byte count already excludes the terminal header. The caller quotes
   the exact all-or-nothing retirement set and a conservative price for its
   exact queue successor. A separately held reserve is never spent here. *)
Definition admit (free retirement queue held : nat) : bool :=
  retirement + queue + held <=? free.

Theorem one_short_refuses free retirement queue held :
  free < retirement + queue + held ->
  admit free retirement queue held = false.
Proof. unfold admit; now apply Nat.leb_gt. Qed.

Theorem exact_fit_admits retirement queue held :
  admit (retirement + queue + held) retirement queue held = true.
Proof. unfold admit; apply Nat.leb_refl. Qed.

Theorem retirement_leaves_queue_and_reserve free retirement queue held used :
  admit free retirement queue held = true -> used <= retirement ->
  queue + held <= free - used.
Proof. unfold admit; intros H Hu; apply Nat.leb_le in H; lia. Qed.

Section QueueAuthority.
  Context {K : Type}.
  Variable member : K -> list K -> bool.
  Hypothesis member_exact : forall k ks, member k ks = true <-> In k ks.
  Definition recovered_queue (selected : bool) (old exact : list K) :=
    if selected then filter (fun k => negb (member k exact)) old else old.

  Theorem cut_before_selection_keeps_old old exact :
    recovered_queue false old exact = old.
  Proof. reflexivity. Qed.

  Theorem selecting_cannot_forget_unfinished old exact k :
    In k old -> ~ In k exact -> In k (recovered_queue true old exact).
  Proof.
    intros Hin Hnot; unfold recovered_queue; apply filter_In; split; auto.
    apply negb_true_iff; destruct (member k exact) eqn:E; auto.
    exfalso; apply Hnot; now apply member_exact.
  Qed.
  (* [absent] is the strict observation under the pinned Pool owner:
     no live receipt, no payload and no pending handoff. A slot hint is
     not evidence here. The owner does not admit a different mutation
     between this observation and selection. *)
  Theorem selecting_cannot_forget_without_retirement_or_absence
      old completed absent k :
    In k old -> ~ In k completed -> ~ In k absent ->
    In k (recovered_queue true old (completed ++ absent)).
  Proof.
    intros Hold Hcompleted Habsent.
    apply selecting_cannot_forget_unfinished; auto.
    rewrite in_app_iff; tauto.
  Qed.

  Theorem selected_checkpoint_clears_exact_absent_old_row
      old completed absent k :
    In k absent -> ~ In k (recovered_queue true old (completed ++ absent)).
  Proof.
    intros Habsent Hkept.
    apply filter_In in Hkept as [_ Htest].
    assert (member k (completed ++ absent) = true) as Hmember.
    { apply member_exact, in_or_app; auto. }
    now rewrite Hmember in Htest.
  Qed.
End QueueAuthority.
