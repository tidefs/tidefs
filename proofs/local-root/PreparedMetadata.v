(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool List Lia.
Import ListNotations.

(* Entries denote exact key + bytes, including deterministic manifest pages.
   The same exclusive writer owns the staging set, Pool barrier and root
   publication. The Pool contract guarantees receipt-backed exact readback on
   success, including retries. We do not model checksum collisions, media or
   decoding; authentication checks record those premises in the caller. *)
Section Publication.
Context {entry : Type}.
Variables (staged predecessor successor : list entry).

Definition covered := forall e, In e successor -> In e predecessor \/ In e staged.
Definition readable (placed : list entry) := forall e, In e staged -> In e placed.

Inductive seal_result (placed : list entry) : Type :=
| Failed
| Sealed (readback : readable placed).

Definition authorize placed (valid : option covered) (seal : seal_result placed) : option (list entry) :=
  match valid, seal with Some _, Sealed _ _ => Some successor | _, _ => None end.

Theorem no_publication_without_exact_readback placed valid published :
  authorize placed valid (Failed placed) <> Some published.
Proof. destruct valid; discriminate. Qed.

Theorem no_publication_for_uncovered_successor placed seal published :
  authorize placed None seal <> Some published.
Proof. destruct seal; discriminate. Qed.

Theorem published_successor_uses_prior_or_readback placed valid seal published :
  authorize placed valid seal = Some published ->
  forall e, In e published -> In e predecessor \/ In e placed.
Proof.
  destruct valid as [Coverage|], seal as [|Readback]; try discriminate.
  cbn. intros Result e Present. injection Result as E. subst published.
  destruct (Coverage e Present) as [Prior|New]; [now left|right; now apply Readback].
Qed.
End Publication.

Section PriorIndex.
Context {entry key : Type}.
Variable entry_key : entry -> key.
Variable key_eq : forall a b : key, {a = b} + {a <> b}.

Definition select (entries : list entry) (k : key) :=
  find (fun e => if key_eq (entry_key e) k then true else false) entries.

(* Rust's decoded prior index records one position per key, with duplicates
   refused. Looking up the key and comparing the whole entry must therefore
   agree with the old membership test over (role, key, checksum). *)
Theorem lookup_exact_iff_prior_member entries e :
  NoDup (map entry_key entries) ->
  (select entries (entry_key e) = Some e <-> In e entries).
Proof.
  intro Unique. split.
  - intro Found. unfold select in Found. now apply find_some in Found as [Member _].
  - induction entries as [|a rest IH]; simpl; [tauto|].
    simpl in Unique. inversion Unique as [|? ? NotMember RestUnique]; subst.
    intros [Equal|Member].
    + subst. destruct (key_eq (entry_key e) (entry_key e)); congruence.
    + destruct (key_eq (entry_key a) (entry_key e)) as [Equal|Different].
      * exfalso. apply NotMember. rewrite Equal. now apply in_map.
      * now apply IH.
Qed.
End PriorIndex.

(* Charge every scheduled metadata read, including inherited bodies. Manifest
   traversal, decoded memory and device wait are different costs; this model
   does not establish that the caller has bounded those costs. *)
Definition metadata_bytes (reads : list nat) := fold_right Nat.add 0 reads.

Definition metadata_fits objects bytes reads :=
  (length reads <=? objects) && (metadata_bytes reads <=? bytes).

Definition admit_serial_metadata stage_objects stage_bytes read_objects read_bytes staged validation :=
  metadata_fits stage_objects stage_bytes staged && metadata_fits read_objects read_bytes validation.

Theorem admitted_validation_fits_both_limits so sb ro rb staged validation :
  admit_serial_metadata so sb ro rb staged validation = true ->
  length validation <= ro /\ metadata_bytes validation <= rb.
Proof.
  unfold admit_serial_metadata, metadata_fits.
  now rewrite !andb_true_iff, !Nat.leb_le; intros [_ H].
Qed.

(* A fixed-size reference in a newly staged object can name an old body
   larger than the entire validation budget. Staging does not read that body. *)
Theorem staging_fits_with_an_oversized_inherited_body budget :
  metadata_fits 2 (S budget) [1] = true /\
  admit_serial_metadata 2 (S budget) 2 (S budget) [1] [1; S (S budget)] = false.
Proof.
  assert (Fits : metadata_fits 2 (S budget) [1] = true).
  { unfold metadata_fits. apply andb_true_iff. split; apply Nat.leb_le;
      cbn; lia. }
  split; [exact Fits|].
  unfold admit_serial_metadata. rewrite Fits.
  apply andb_false_iff. right. unfold metadata_fits.
  apply andb_false_iff. right. apply Nat.leb_gt. cbn. lia.
Qed.

Print Assumptions admitted_validation_fits_both_limits.
Print Assumptions staging_fits_with_an_oversized_inherited_body.

(* This ledger counts issued work, not live slots, buffers or pins. The
   caller supplies the admitted length and records every body submission
   exactly once. Receipt, frame and scratch limits are separate. *)
Inductive validation_event :=
| IssueBody (bytes : nat)
| RefuseBeforeIssue
| RejectResult
| RequestCancel
| CollectResult.

Fixpoint issued_bodies (trace : list validation_event) : list nat :=
  match trace with
  | [] => []
  | IssueBody n :: tail => n :: issued_bodies tail
  | _ :: tail => issued_bodies tail
  end.

Definition debit_event reads bytes event : option (nat * nat) :=
  match event with
  | IssueBody n =>
      if (0 <? reads) && (n <=? bytes)
      then Some (reads - 1, bytes - n)
      else None
  | _ => Some (reads, bytes)
  end.

Fixpoint debit_trace reads bytes trace : option (nat * nat) :=
  match trace with
  | [] => Some (reads, bytes)
  | event :: tail =>
      match debit_event reads bytes event with
      | Some (r, b) => debit_trace r b tail
      | None => None
      end
  end.

Theorem issued_work_and_remaining_equal_initial trace reads bytes left_reads left_bytes :
  debit_trace reads bytes trace = Some (left_reads, left_bytes) ->
  length (issued_bodies trace) + left_reads = reads /\
  metadata_bytes (issued_bodies trace) + left_bytes = bytes.
Proof.
  revert reads bytes. induction trace as [|event tail IH]; intros reads bytes H.
  - cbn in H. inversion H. auto.
  - destruct event as [n| | | |]; try exact (IH reads bytes H).
    change (match debit_event reads bytes (IssueBody n) with
            | Some (r, b) => debit_trace r b tail
            | None => None
            end = Some (left_reads, left_bytes)) in H.
    unfold debit_event in H.
    destruct ((0 <? reads) && (n <=? bytes)) eqn:Room; [|discriminate].
    apply andb_true_iff in Room as [Count Bytes].
    apply Nat.ltb_lt in Count. apply Nat.leb_le in Bytes.
    apply IH in H as [Counts BodyBytes]. unfold metadata_bytes in *. cbn. lia.
Qed.

Theorem canceled_and_collected_read_cannot_fund_another n :
  debit_trace 1 n [IssueBody n; RequestCancel; RejectResult; CollectResult; IssueBody 0] = None.
Proof. simpl. now rewrite Nat.leb_refl. Qed.

Theorem exhausted_byte_credit_refuses_even_with_reads_left n :
  debit_trace 2 n [IssueBody n; RejectResult; CollectResult; IssueBody 1] = None.
Proof. simpl. now rewrite Nat.leb_refl, Nat.sub_diag. Qed.

Print Assumptions issued_work_and_remaining_equal_initial.
Print Assumptions canceled_and_collected_read_cannot_fund_another.
Print Assumptions exhausted_byte_credit_refuses_even_with_reads_left.
