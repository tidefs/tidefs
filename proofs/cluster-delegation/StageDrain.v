(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder.
Import ListNotations.
(* One dedicated QP/CQ and one already posted WR. Only the trusted provider
   can report a CQ event. No reconnect, MR reuse or timeout drains this slot.
   Fresh work IDs and exclusive CQ ownership are assumptions of attribution.
   Done represents local quiescence, never remote acceptance or persistence. *)
Record wr := Wr { qpn:nat; wrid:nat; receive:bool }.
Definition same a b := (qpn a =? qpn b) && (wrid a =? wrid b) && Bool.eqb (receive a) (receive b).
Lemma same_exact a b : same a b=true <-> a=b.
Proof. unfold same. rewrite !andb_true_iff,!Nat.eqb_eq. destruct a,b; simpl; destruct receive0,receive1; simpl; intuition congruence. Qed.
Inductive obs := Again | CloseGrant | Ambiguous | Successful (got:wr).
Inductive phase := Pending | Quarantined | Done.
Section Flight.
Variables (posted:wr) (g id:nat).
Definition update (p:phase) (o:obs) := match p,o with
 | Pending,Successful got => if same got posted then Done else Quarantined
 | Pending,Ambiguous => Quarantined
 | _,_ => p end.
Definition effects (p:phase) (o:obs) := match o with
 | CloseGrant => [Recall g]
 | Successful got => match p with Pending => if same got posted then [EndUse g id] else [] | _ => [] end
 | _ => [] end.
Fixpoint trace p os := match os with [] => [] | o::rest => effects p o ++ trace (update p o) rest end.
Definition no_finish es := Forall (fun e => ~ discharges e g id) es.
Lemma quarantine_keeps_pin os : no_finish (trace Quarantined os).
Proof. induction os as [|o rest IH]; simpl; [constructor|]. destruct o; simpl; auto. constructor; [simpl; tauto|auto]. Qed.
Lemma nonmatching_keeps_pin os : ~In (Successful posted) os -> no_finish (trace Pending os).
Proof. induction os as [|o rest IH]; simpl; [constructor|]. intros N. specialize (IH ltac:(tauto)). destruct o; simpl; auto using quarantine_keeps_pin.
 - constructor; [simpl; tauto|auto].
 - destruct (same got posted) eqn:S; simpl; auto using quarantine_keeps_pin. apply same_exact in S; subst. tauto.
Qed.
Theorem no_matching_completion_no_return h os : pinned h g id -> ~In (Successful posted) os ->
 can_return (run (trace Pending os) h) g=false.
Proof. intros P N. exact (cannot_return_undrained h g id _ P (nonmatching_keeps_pin os N)). Qed.
Theorem quarantine_no_return_even_after_matching_completion h os : pinned h g id ->
 can_return (run (trace Quarantined os) h) g=false.
Proof. intro P. exact (cannot_return_undrained h g id _ P (quarantine_keeps_pin os)). Qed.
End Flight.
