(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder Reservations.
Import ListNotations.

(* Follow one authentic offer selected from an applied row. From that instant
   its bytes may be delayed or copied indefinitely. Other owners' gates are
   abstracted away. The exact holder's authenticated/drained return is required
   only when removing its matching serial; time and leader loss cannot do so. *)
Definition backs b w t := exists r, In r (rows b) /\ owner r=w /\ issued r=t.
Section InFlight.
Variables (who:nat) (ticket:grant).
Definition protected b h := backs b who ticket \/ can_return h (serial ticket)=true.
Inductive movement : (book*holder) -> (book*holder) -> Prop :=
 | Local b h e : movement (b,h) (b,step h e)
 | Issue b h w m b' t : acquire b w m=Some (b',t) -> movement (b,h) (b',h)
 | Closing b h w g : movement (b,h) (start_recall b w g,h)
 | Release b h w g : (w=who -> g=serial ticket -> can_return h g=true) ->
                      movement (b,h) (returned b w g,h).
Lemma protected_step b h b' h' : movement (b,h) (b',h') -> protected b h -> protected b' h'.
Proof. intros M; inversion M as [b0 h0 e|b0 h0 w m out issued' Acq|b0 h0 w g|b0 h0 w g Rel]; subst; intros [K|R]; unfold protected; auto using return_step.
 - left. unfold acquire in Acq. destruct (forallb _ _) eqn:B; inversion Acq; subst. destruct K as (r & I & W & T).
   exists r; simpl; auto.
 - left. destruct K as (r & I & W & T). exists (mark w g r); split; [now apply in_map|].
   unfold mark; destruct (exact w g r); auto.
 - destruct K as (r & I & W & T). destruct (exact w g r && closing r) eqn:B.
   + right. apply andb_true_iff in B as [B _]. unfold exact in B. apply andb_true_iff in B as [K G].
     apply Nat.eqb_eq in K,G. rewrite W in K; rewrite T in G; subst; now apply Rel.
   + left; exists r; split; auto. simpl. apply filter_In; split; auto. now rewrite B.
Qed.
Inductive path : book -> holder -> book -> holder -> Prop :=
 | Refl b h : path b h b h
 | More b h b' h' b'' h'' : path b h b' h' -> movement (b',h') (b'',h'') -> path b h b'' h''.
Theorem delivered_offer_backed_or_retired b h b' h' : backs b who ticket -> path b h b' h' -> protected b' h'.
Proof. intros K P. induction P; [now left|eapply protected_step; eauto]. Qed.
Theorem delayed_offer_cannot_admit_after_removal b h b' h' op id :
 backs b who ticket -> path b h b' h' -> ~backs b' who ticket ->
 begin_use (offer h' ticket) (serial ticket) op id=None.
Proof. intros K P N. destruct (delivered_offer_backed_or_retired _ _ _ _ K P) as [B|R]; [contradiction|].
 exact (no_resurrection h' (serial ticket) [Offer ticket] (serial ticket) op id R (Nat.le_refl _)). Qed.
End InFlight.
