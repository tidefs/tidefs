(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Each result belongs to one exact record in the already durable readback.
   Worker completion order is not record order. The collector restores
   input order; bounded waves must retain the first error and cannot expose
   a partially verified index. Bytes and all checks are parameters here. *)
Section OrderedReadback.
  Context {Record Error : Type}.
  Variable verify : Record -> option Error.

  Fixpoint first_error (ordered : list (option Error)) : option Error :=
    match ordered with
    | [] => None
    | Some e :: _ => Some e
    | None :: rest => first_error rest
    end.

  Definition first_of (a b : option Error) :=
    match a with Some _ => a | None => b end.

  Lemma first_error_app left right :
    first_error (left ++ right) = first_of (first_error left) (first_error right).
  Proof. induction left as [|[e|] tail IH]; simpl; auto. Qed.

  (* Width refusal has not run the verifier. A completed verifier's
     first error is final; do not retry it as an admission failure. *)
  Definition complete_or_inline records (completed : option (option Error)) :=
    match completed with
    | Some result => result
    | None => first_error (map verify records)
    end.

  Lemma refused_width_uses_physical_order records :
    complete_or_inline records None = first_error (map verify records).
  Proof. reflexivity. Qed.

  Lemma completed_failure_is_final records error :
    complete_or_inline records (Some (Some error)) = Some error.
  Proof. reflexivity. Qed.

  Theorem bounded_waves_match_serial (waves : list (list Record)) :
    first_error (map verify (concat waves)) =
    fold_right (fun wave later => first_of (first_error (map verify wave)) later)
      None waves.
  Proof. induction waves as [|wave tail IH]; simpl; auto.
    now rewrite map_app, first_error_app, IH.
  Qed.

  Theorem verified_index_has_no_failed_record records :
    first_error (map verify records) = None -> Forall (fun r => verify r = None) records.
  Proof.
    induction records as [|r tail IH]; simpl; intros clean; [constructor|].
    destruct (verify r) as [e|] eqn:verified; [discriminate|].
    now constructor; auto.
  Qed.
End OrderedReadback.

(* Demand is the number of minimum-size record groups in this batch.
   Admission does not change the first result in physical record order. *)
From Stdlib Require Import Arith PeanoNat.

Definition readback_width demand cpus pool_cap node_cap :=
  Nat.min demand (Nat.min cpus (Nat.min pool_cap node_cap)).

Theorem readback_width_fits demand cpus pool_cap node_cap :
  readback_width demand cpus pool_cap node_cap <= demand /\
  readback_width demand cpus pool_cap node_cap <= cpus /\
  readback_width demand cpus pool_cap node_cap <= pool_cap /\
  readback_width demand cpus pool_cap node_cap <= node_cap.
Proof.
  unfold readback_width. repeat split.
  - apply Nat.le_min_l.
  - eapply Nat.le_trans; [apply Nat.le_min_r | apply Nat.le_min_l].
  - eapply Nat.le_trans; [apply Nat.le_min_r |].
    eapply Nat.le_trans; [apply Nat.le_min_r | apply Nat.le_min_l].
  - eapply Nat.le_trans; [apply Nat.le_min_r |].
    eapply Nat.le_trans; [apply Nat.le_min_r | apply Nat.le_min_r].
Qed.

(* Each attempt is an exact reservation under the existing Pool and host
   admission checks. No failed attempt leaves a partial reservation. *)
From Stdlib Require Import Bool Lia.

Definition fits_spare pool_cap pool_active host_cap host_active width :=
  (pool_active + width <=? pool_cap) && (host_active + width <=? host_cap).

Fixpoint spare_width pool_cap pool_active host_cap host_active candidates :=
  match candidates with
  | [] => 0
  | width :: rest =>
      if fits_spare pool_cap pool_active host_cap host_active width then width
      else spare_width pool_cap pool_active host_cap host_active rest
  end.

Theorem smaller_readback_preserves_active_worker_bounds
    pool_cap pool_active host_cap host_active candidates :
  pool_active <= pool_cap -> host_active <= host_cap ->
  let width := spare_width pool_cap pool_active host_cap host_active candidates in
  pool_active + width <= pool_cap /\ host_active + width <= host_cap.
Proof.
  intros pool_ok host_ok. induction candidates as [|candidate rest IH].
  - simpl. lia.
  - cbn [spare_width].
    destruct (fits_spare pool_cap pool_active host_cap host_active candidate) eqn:fit;
      [|exact IH].
    unfold fits_spare in fit. apply Bool.andb_true_iff in fit as [P H].
    now apply Nat.leb_le in P; apply Nat.leb_le in H.
Qed.
