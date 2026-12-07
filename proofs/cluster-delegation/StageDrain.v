(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder.
Import ListNotations.
(* Before posting, failure to open the provider needs no CQ observation.
   Recall during this setup still waits for the frame pin. Dropping the idle
   setup discharges only its fresh use, even if other reads share the grant. *)
Theorem recalled_idle_setup_failure g floor id others : 0<g -> ~In id others ->
 let closing := recall (Holder floor (Some (Slot (Grant g Read) id (id::others)))) g in
 can_return closing g=false /\
 can_return (end_use closing g id) g=match others with []=>true | _=>false end.
Proof. intros Positive Fresh. cbv zeta. assert (Floor:g<=Nat.max g floor) by apply Nat.le_max_l.
 apply Nat.leb_le in Floor. apply Nat.ltb_lt in Positive.
 unfold recall, can_return, end_use; cbn [settle resident pins stopped ticket serial high].
 rewrite Nat.eqb_refl. cbn [remove]. destruct (Nat.eq_dec id id); [|contradiction].
 rewrite notin_remove by exact Fresh. destruct others; cbn [settle resident pins stopped ticket serial];
 rewrite Floor; cbn [resident stopped ticket serial]; rewrite ?Positive, ?Floor, ?Nat.ltb_irrefl; auto. Qed.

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

(* Discard-only CQ observer on an exclusive receive QP. A flushed WC has no
   valid opcode or length. Bind it to the sole outstanding receive by the
   known QP, WR ID and successful local ERR request. No payload action. *)
Inductive discard_report := EmptyCQ | BrokenCQ | FlushWC (qp id:nat)
 | RacedWC (got:wr) (bounded:bool).
Definition classify_discard (requested:bool) (posted:wr) (r:discard_report) :=
 match r with
 | EmptyCQ => Again
 | FlushWC qp id => if requested && receive posted && (qp =? qpn posted) && (id =? wrid posted)
                    then Successful posted else Ambiguous
 | RacedWC got bounded => if requested && receive posted && same got posted && bounded
                          then Successful posted else Ambiguous
 | BrokenCQ => Ambiguous end.
Theorem attributed_flush_only requested posted qp id :
 classify_discard requested posted (FlushWC qp id) = Successful posted <->
 requested=true /\ receive posted=true /\ qp=qpn posted /\ id=wrid posted.
Proof. simpl. destruct (_ && _) eqn:E; rewrite ?Bool.andb_true_iff, ?Nat.eqb_eq in *;
 repeat rewrite Bool.andb_true_iff in *; repeat rewrite Nat.eqb_eq in *;
 split; intros; try tauto; try discriminate; try reflexivity.
 exfalso. apply Bool.not_true_iff_false in E. apply E. repeat rewrite Bool.andb_true_iff.
 repeat rewrite Nat.eqb_eq. tauto. Qed.
Theorem discard_without_evidence_keeps_pin h posted g id requested reports :
 pinned h g id -> Forall (fun r => classify_discard requested posted r <> Successful posted) reports ->
 can_return (run (trace posted g id Pending (map (classify_discard requested posted) reports)) h) g=false.
Proof. intros P H. apply no_matching_completion_no_return; auto. intro I.
 apply in_map_iff in I as [r [E I]]. rewrite Forall_forall in H. exact (H r I E). Qed.

(* Splitting one discard observation across bounded waits does not reset
   its phase or invent a holder event. Only empty polls may be elided. *)
Lemma empty_waits_preserve_trace posted g id p n os :
 trace posted g id p (repeat Again n ++ os) = trace posted g id p os.
Proof. induction n; simpl; auto. destruct p; simpl; apply IHn. Qed.
(* The owner retains one posted SEND across waits. Neither empty CQ polls
   nor a recall is a completion. After the first matching WC even a duplicate
   cannot retire a second use. This says nothing about the remote receive. *)
Theorem recalled_send_resumes_once posted g id before after :
 trace posted g id Pending
  (repeat Again before ++ CloseGrant :: repeat Again after ++ [Successful posted; Successful posted])
 = [Recall g; EndUse g id].
Proof. rewrite empty_waits_preserve_trace. cbn [trace effects update].
 rewrite empty_waits_preserve_trace. cbn [trace effects update].
 assert (same posted posted=true) as S by (apply same_exact; reflexivity).
 now rewrite S. Qed.
Theorem resumed_flush_ends_exactly_one_use posted g id before after :
 receive posted=true ->
 trace posted g id Pending
  (repeat Again before ++ classify_discard true posted (FlushWC (qpn posted) (wrid posted)) :: repeat Again after)
 = [EndUse g id].
Proof. intros R. rewrite empty_waits_preserve_trace.
 assert (classify_discard true posted (FlushWC (qpn posted) (wrid posted))=Successful posted) as E
 by (apply attributed_flush_only; auto). rewrite E. cbn [trace effects update].
 assert (same posted posted=true) as S by (apply same_exact; reflexivity). rewrite S.
 now rewrite <- (app_nil_r (repeat Again after)), empty_waits_preserve_trace. Qed.

(* A reader device and its pending receive pin the same grant separately.
   After recall, releasing just one never frees the other. The flush is
   the attributed provider event, not the expiration of the read deadline. *)
Theorem device_close_and_receive_flush_are_separate h posted g rx dev before after :
 receive posted=true -> rx<>dev -> pinned h g rx -> pinned h g dev ->
 let flushed := trace posted g rx Pending
   (repeat Again before ++ classify_discard true posted (FlushWC (qpn posted) (wrid posted)) :: repeat Again after) in
 can_return (run (Recall g :: flushed) h) g=false /\
 can_return (run [Recall g; EndUse g dev] h) g=false.
Proof. intros R D RX DEV; cbv zeta. rewrite (resumed_flush_ends_exactly_one_use _ _ _ _ _ R).
 split; [apply (cannot_return_undrained _ _ dev _ DEV)|apply (cannot_return_undrained _ _ rx _ RX)];
 repeat constructor; simpl; intuition congruence. Qed.
