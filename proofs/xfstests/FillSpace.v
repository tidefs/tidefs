(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Capacity here is capacity granted for new committed fill bytes, not raw disk
   capacity or statvfs space. Byte charging is the idealized single-writer
   contract; metadata, redundancy, alignment and reservations set the budget
   outside this model. A removed file can still occupy space pending reclaim. *)
Inductive state := Live (room : nat) (committed : list nat)
                 | Removed (room pending : nat).
Inductive reply := Wrote (count : nat) | NoSpace.

Definition append room image bytes :=
  let n := Nat.min (length bytes) room in
  (if Nat.eqb n 0 && negb (Nat.eqb (length bytes) 0) then NoSpace else Wrote n,
   Live (room - n) (image ++ firstn n bytes)).

Theorem no_space_exact room image bytes : fst (append room image bytes) = NoSpace <->
  room = 0 /\ bytes <> [].
Proof.
  unfold append. cbn. destruct bytes as [|b bs]; [simpl; intuition discriminate|].
  destruct room; simpl; intuition congruence.
Qed.

Theorem committed_prefix room image bytes :
  forall n, fst (append room image bytes) = Wrote n ->
  snd (append room image bytes) = Live (room - n) (image ++ firstn n bytes) /\
  n <= room /\ n <= length bytes.
Proof.
  intros n. unfold append. destruct (_ && _) eqn:E; cbn; [discriminate|].
  intros H. injection H as <-. repeat split; lia.
Qed.

Theorem refusal_unchanged room image bytes : fst (append room image bytes) = NoSpace ->
  snd (append room image bytes) = Live room image.
Proof.
  intros H. apply no_space_exact in H as [-> _].
  unfold append. rewrite Nat.min_0_r. cbn. now rewrite app_nil_r.
Qed.

Definition charged entry := match entry with
  | Live room image => room + length image
  | Removed room pending => room + pending
  end.

Theorem append_conserves room image bytes :
  charged (snd (append room image bytes)) = charged (Live room image).
Proof. unfold append; cbn. rewrite length_app, length_firstn. lia. Qed.

Definition unlink room (image : list nat) := Removed room (length image).
Definition reclaim room pending amount :=
  let n := Nat.min pending amount in Removed (room + n) (pending - n).

Theorem unlink_defers_charge room image : charged (unlink room image) = charged (Live room image).
Proof. reflexivity. Qed.

Theorem reclaim_cannot_overcredit room pending amount :
  exists n, n <= pending /\ n <= amount /\ reclaim room pending amount = Removed (room + n) (pending - n).
Proof. exists (Nat.min pending amount); unfold reclaim; repeat split; lia. Qed.

Theorem reclaim_restores_initial initial room image :
  charged (Live room image) = initial ->
  reclaim room (length image) (length image) = Removed initial 0.
Proof. cbn. unfold reclaim. rewrite Nat.min_id, Nat.sub_diag. congruence. Qed.

Inductive event := Append (bytes : list nat) | Unlink | Reclaim (amount : nat).
Definition step entry op :=
  match entry, op with
  | Live room image, Append bytes => snd (append room image bytes)
  | Live room image, Unlink => unlink room image
  | Removed room pending, Reclaim amount => reclaim room pending amount
  | _, _ => entry
  end.

Theorem charged_step entry op : charged (step entry op) = charged entry.
Proof.
  destruct entry, op; cbn [step]; try reflexivity.
  - apply append_conserves.
  - unfold charged, reclaim. generalize (Nat.le_min_l pending amount). lia.
Qed.

Theorem charged_trace entry ops : charged (fold_left step ops entry) = charged entry.
Proof.
  revert entry. induction ops as [|op ops IH]; intros entry; simpl; auto.
  rewrite IH. apply charged_step.
Qed.

Theorem fully_reclaimed_trace initial ops room :
  fold_left step ops (Live initial []) = Removed room 0 -> room = initial.
Proof.
  intros H. pose proof (charged_trace (Live initial []) ops) as C.
  rewrite H in C. cbn in C. lia.
Qed.

(* Media credit is in framed bytes and excludes the containment reserve. A
   buffered group must account for the entire outstanding demand and the cost
   of publishing it, not just the next userspace payload. *)
Definition admits credit queued next publish := queued + next + publish <=? credit.

Theorem refusal_preserves_previous_budget credit queued next publish :
  queued + publish <= credit -> admits credit queued next publish = false ->
  queued + publish <= credit < queued + next + publish.
Proof. unfold admits. intros H E. apply Nat.leb_gt in E. auto. Qed.

Theorem publish_after_admission credit queued next publish actual :
  admits credit queued next publish = true -> actual <= queued + next ->
  publish <= credit - actual.
Proof. unfold admits. intros E H. apply Nat.leb_le in E. lia. Qed.

Example isolated_request_is_not_a_reservation :
  (3 <=? 9) = true /\ admits 9 6 3 1 = false.
Proof. split; reflexivity. Qed.
