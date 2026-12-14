(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder Reservations.
Import ListNotations.

(* One already queued writer. Cancellation/activation ends this interval. A
   rejected, delayed or merely proposed release is NoEffect; only a committed
   qualified release becomes DropRow. Recall doesn't remove a reservation. *)
Inductive during_wait := NewReader | ActivateWriter | MarkRow (w g:nat) | DropRow (w g:nat) | NoEffect.
Definition activate b writer := match rows b with
 | [] => apply_command b (Acquire writer Write) | _ => b end.
Definition waiting_step writer b e := match e with
 | NewReader | NoEffect => b | ActivateWriter => activate b writer
 | MarkRow w g => start_recall b w g | DropRow w g => returned b w g end.
Definition holds b w g := exists r, In r (rows b) /\ owner r = w /\ serial (issued r) = g.
Definition discards w g e := match e with DropRow k n => k = w /\ n = g | _ => False end.
Lemma holding_blocks b w g writer : holds b w g -> activate b writer = b.
Proof. intros (r & I & _). unfold activate. destruct (rows b); [contradiction|reflexivity]. Qed.
Lemma hold_wait_step b w g writer e : holds b w g -> ~discards w g e -> holds (waiting_step writer b e) w g.
Proof. intros P N. destruct e as [| |k n|k n|]; simpl; auto.
 - now rewrite (holding_blocks b w g writer P).
 - destruct P as (r & I & H & S). exists (mark k n r); split; [now apply in_map|].
   unfold mark; destruct (exact k n r); auto.
 - destruct P as (r & I & H & S). exists r; split; auto. simpl. apply filter_In; split; auto.
   apply negb_true_iff. destruct (exact k n r) eqn:B; auto. unfold exact in B.
   apply andb_true_iff in B as [O G]. apply Nat.eqb_eq in O,G. exfalso; apply N; split; congruence.
Qed.
Theorem writer_waits_for_each_committed_return b w g writer es : holds b w g ->
 Forall (fun e => ~discards w g e) es ->
 let after := fold_left (waiting_step writer) es b in holds after w g /\ activate after writer = after.
Proof. intros P L. assert (holds (fold_left (waiting_step writer) es b) w g) as H.
 { revert b P; induction L; simpl; auto using hold_wait_step. }
 split; [exact H|exact (holding_blocks _ w g writer H)]. Qed.

(* Project the exact owner/incarnation (one abstract principal) and grant
   from the applied rows. Inspection never calls [waiting_step]. *)
Definition wait_report b (active : option (nat * nat)) caller ticket :=
 match active with
 | Some (who, t) => if (who =? caller) && (t =? ticket)
   then Some (map (fun r => (owner r, serial (issued r))) (rows b)) else None
 | None => None end.
Theorem report_requires_current_owner b active caller ticket xs :
 wait_report b active caller ticket = Some xs -> active = Some (caller, ticket).
Proof. destruct active as [[who t]|]; simpl; [|discriminate].
 destruct ((who =? caller) && (t =? ticket)) eqn:E; [|discriminate].
 apply andb_true_iff in E as [W T]. apply Nat.eqb_eq in W,T. now subst. Qed.
Theorem report_exact_blocker b caller ticket xs w g :
 wait_report b (Some (caller,ticket)) caller ticket = Some xs ->
 (In (w,g) xs <-> holds b w g).
Proof. unfold wait_report; rewrite !Nat.eqb_refl. intros [= <-]. unfold holds.
 rewrite in_map_iff. split.
 - intros (r & E & I). inversion E. exists r; auto.
 - intros (r & I & W & G). exists r; split; [now rewrite W,G | exact I]. Qed.

(* The filesystem diagnostic is a projection, not a reservation command.
   Authentication binds an enrolled writer and the exact filesystem domain.
   "Fresh" stands for a leader barrier on this request, not TCP liveness. *)
Definition filesystem_status filesystem enrolled_writer exact_domain fresh b :=
 if filesystem && enrolled_writer && exact_domain && fresh
 then Some (map (fun r => (owner r, serial (issued r))) (rows b)) else None.
Definition inspect_filesystem_status filesystem enrolled_writer exact_domain fresh b :=
 (b, filesystem_status filesystem enrolled_writer exact_domain fresh b).
Theorem filesystem_status_does_not_change_reservations fs writer domain fresh b :
 fst (inspect_filesystem_status fs writer domain fresh b) = b.
Proof. reflexivity. Qed.
Theorem filesystem_status_requires_fresh_enrolled_domain fs writer domain fresh b report :
 filesystem_status fs writer domain fresh b = Some report ->
 fs = true /\ writer = true /\ domain = true /\ fresh = true /\
 forall w g, In (w, g) report <-> holds b w g.
Proof.
 unfold filesystem_status. destruct fs, writer, domain, fresh; simpl; try discriminate.
 intros [= <-]. repeat split; try reflexivity.
 all: intros; unfold holds in *.
 - apply in_map_iff in H as (r & E & I). inversion E. exists r; auto.
 - apply in_map_iff. destruct H as (r & I & W & G). exists r; split; [now rewrite W,G|exact I].
Qed.
Theorem filesystem_status_in_minority_is_unknown fs writer domain b :
 filesystem_status fs writer domain false b = None.
Proof. unfold filesystem_status. now rewrite andb_false_r. Qed.
