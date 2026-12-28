(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One Pool issues a bounded stage at a time. Provider execution checks
   predecessor, exact writes, barrier, readback and required postconditions.
   Success authorizes only the named successor turn. *)
Inductive Step := Body | Inventory | First | Second | Settled | Fenced.
Record Evidence := Completed { prior : bool; exact : bool; barrier : bool;
                               readback : bool; mates : bool }.
Definition complete e := prior e && exact e && barrier e && readback e && mates e.
Definition advance s e := if complete e then
   match s with Body => Inventory | Inventory => First | First => Second
              | Second => Settled | _ => s end
   else Fenced.
Definition run a b c := advance (advance (advance Inventory a) b) c.
Theorem no_failed_successor s e : complete e = false -> advance s e = Fenced.
Proof. unfold advance. intros H. now rewrite H. Qed.
Theorem no_failed_selection a b c : run a b c = Settled ->
  complete a = true /\ complete b = true /\ complete c = true.
Proof. unfold run, advance. destruct (complete a), (complete b), (complete c);
  try discriminate; auto. Qed.
Theorem verified_reads e : complete e = true -> readback e = true /\ mates e = true.
Proof. unfold complete. repeat rewrite andb_true_iff. intuition. Qed.
Theorem no_reissue e : advance Fenced e = Fenced.
Proof. unfold advance. destruct (complete e); reflexivity. Qed.
Print Assumptions no_failed_selection.
Print Assumptions verified_reads.

(* Nonblocking admission on one import. The shared side is held from the
   last growth check through the semantic edit. A cut claims the other
   side only while publishing its ticket. An older exclusive preparation
   checks out under the owner mutex, recording its credit before unlock. *)
Module BufferedEdit.
Inductive prior := Idle | FileCut | Exclusive.
Definition ready (p : prior) funded :=
  match p with Idle => true | FileCut => funded | Exclusive => false end.
Definition claim (readers : nat) (p next : prior) :=
  match readers, p with 0, Idle => next | _, _ => p end.
Inductive during (readers : nat) : prior -> prior -> Prop :=
  | Return p : during readers p Idle
  | Start p next : during readers p (claim readers p next)
  | More p q r : during readers p q -> during readers q r -> during readers p r.
Theorem checked_interval n p q funded :
  during (S n) p q -> ready p funded = true -> ready q funded = true.
Proof. intro H. induction H; cbn; auto. Qed.
Theorem no_new_exclusive n p q funded :
  during (S n) p q -> ready p funded = true -> q <> Exclusive.
Proof. intros H G. pose proof (checked_interval n p q funded H G).
  intro E. subst q. discriminate. Qed.
Theorem accepts_independent_file : ready FileCut true = true.
Proof. reflexivity. Qed.
Theorem older_exclusive_yields funded : ready Exclusive funded = false.
Proof. reflexivity. Qed.
Theorem older_can_finish n p : during (S n) p Idle.
Proof. constructor. Qed.
Theorem last_return_readmits : claim 0 Idle Exclusive = Exclusive.
Proof. reflexivity. Qed.
Print Assumptions checked_interval.
Print Assumptions no_new_exclusive.
End BufferedEdit.

Module SequencedCustody.
Inductive state := Idle | Ready (n : nat) | Posted (n : nat) | Revoked.
Definition issue s := match s with Ready n => Posted n | _ => s end.
Definition terminal s presented ok :=
  match s with
  | Posted n => if (n =? presented) && ok then Ready (S n) else Revoked
  | _ => Revoked
  end.
Definition abandon s := match s with Idle => Idle | _ => Revoked end.
Theorem exact_done_keeps_the_lease n : terminal (issue (Ready n)) n true = Ready (S n).
Proof. simpl. now rewrite Nat.eqb_refl. Qed.
Theorem mirror_mate_keeps_the_lease n :
  terminal (issue (terminal (issue (Ready n)) n true)) (S n) true = Ready (S (S n)).
Proof. now rewrite !exact_done_keeps_the_lease. Qed.
Theorem wrong_sequence_revokes n m ok : n <> m -> terminal (Posted n) m ok = Revoked.
Proof. intro H. simpl. now rewrite (proj2 (Nat.eqb_neq n m) H). Qed.
Theorem abandonment_does_not_readmit n : issue (abandon (Ready n)) = Revoked.
Proof. reflexivity. Qed.

Inductive purpose := Ordinary | PriorFile | Forced | Refill | Maintenance.
Definition allowed p forced pause notice :=
  match p with
  | Refill => negb (forced || pause)
  | Maintenance => negb (forced || pause || notice)
  | Forced => forced
  | Ordinary | PriorFile => negb (forced || (notice && negb pause))
  end.
Theorem drain_retains_final_sync notice : allowed Ordinary false true notice = true.
Proof. destruct notice; reflexivity. Qed.
Theorem drain_blocks_new_maintenance forced notice : allowed Maintenance forced true notice = false.
Proof. destruct forced, notice; reflexivity. Qed.
Theorem drain_blocks_refill forced notice : allowed Refill forced true notice = false.
Proof. destruct forced; reflexivity. Qed.
Theorem forced_work_can_finish_during_drain notice : allowed Forced true true notice = true.
Proof. reflexivity. Qed.

(* Returning before any effect is different from abandoning WORK after it
   can have reached a member, even if the latest Barrier was collected. *)
Inductive work := Clean | Exposed | TailOwed | Done.
Definition release w :=
  match w with Exposed | TailOwed => Revoked | Clean | Done => Idle end.
Theorem premature_return_never_reopens w : w = Exposed \/ w = TailOwed -> release w = Revoked.
Proof. intros [H | H]; subst w; reflexivity. Qed.
Theorem clean_decline_returns_admission : release Clean = Idle.
Proof. reflexivity. Qed.

Definition clear_notice (seen current : nat) satisfied :=
  if satisfied && (seen =? current) then 0 else current.
Theorem refused_cut_keeps_notice seen current : clear_notice seen current false = current.
Proof. reflexivity. Qed.
Theorem completed_cut_keeps_newer_notice seen current :
  seen <> current -> clear_notice seen current true = current.
Proof. intro H. unfold clear_notice. now rewrite (proj2 (Nat.eqb_neq seen current) H). Qed.

(* The registration write side excludes new transfers; the admission
   write side also excludes new assembly grants after the first sample. *)
Definition grant_assembly (admission_excluded : bool) assemblies :=
  if admission_excluded then assemblies else S assemblies.
Theorem assembly_cannot_cross_idle_sample n : grant_assembly true n = n.
Proof. reflexivity. Qed.
End SequencedCustody.

Module PublicationSeat.
Inductive ticket := Absent | Reserved | Issued | OrdinaryDecline.
Definition try_cut (slot free : bool) := if andb slot free then Reserved else Absent.
Definition post t (fits : bool) := match t with
  | Reserved => if fits then Issued else OrdinaryDecline
  | _ => t
  end.
Theorem full_port_cannot_decline free fits : post (try_cut false free) fits = Absent.
Proof. reflexivity. Qed.
Theorem decline_needs_paid_turn slot free fits :
  post (try_cut slot free) fits = OrdinaryDecline -> slot = true /\ free = true /\ fits = false.
Proof. destruct slot, free, fits; simpl; intros; auto; discriminate. Qed.
Theorem transfer_once fits : post Issued fits = Issued.
Proof. reflexivity. Qed.
Definition can_start (live : bool) (t : ticket) :=
  match t with Reserved => live | _ => false end.
Theorem no_new_authority_after_issue live : can_start live Issued = false.
Proof. reflexivity. Qed.
Theorem closed_port_cannot_start t : can_start false t = false.
Proof. destruct t; reflexivity. Qed.
Print Assumptions full_port_cannot_decline.
Print Assumptions decline_needs_paid_turn.
Print Assumptions transfer_once.
Print Assumptions no_new_authority_after_issue.
Print Assumptions closed_port_cannot_start.
End PublicationSeat.
