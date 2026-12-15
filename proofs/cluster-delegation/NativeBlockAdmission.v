(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat Lia.
Require Import NativeBlockCompletion.

(* Direct-only experiment. An origin is an observation at an actual Linux
   boundary, not a tag supplied by the holder or caller. This does not
   assert that Linux always routes a caller through that boundary, that an
   external actor cannot issue BIOs, or that a stock kernel has this gate. *)
Inductive origin := FileOpen | InternalOpen | PartitionOpen.
Definition open_allowed path direct :=
  match path with FileOpen => direct | _ => false end.

Inductive method := ReadIter | WriteIter | FileSync
  | Mapping | Splice | Fallocate | RawCommand | AttachConsumer.
Inductive route := Refused | Queue (op : operation).
Record file_use := Use {
  method_used : method;
  direct_now : bool;
  user_pages : bool;
  sync_iter : bool;
  aligned : bool;
  exact_page : bool
}.
Definition route_use u :=
  let exact_dio := direct_now u && user_pages u && sync_iter u &&
                    aligned u && exact_page u in
  match method_used u with
  | ReadIter => if exact_dio then Queue Read else Refused
  | WriteIter => if exact_dio then Queue StableWrite else Refused
  | FileSync => if direct_now u then Queue Flush else Refused
  | _ => Refused
  end.

(* A lower short result is an error, never a request to read the cache or
   to buffer remaining data. The queue is the only success authority. *)
Definition file_result g u got decided exact_result :=
  match route_use u with
  | Refused => false
  | Queue expected => exact_result && same_op expected (kind got) &&
      snd (complete g got decided)
  end.

Theorem native_direct_open_excludes_internal_and_partition path direct :
  open_allowed path direct = true -> path = FileOpen /\ direct = true.
Proof. destruct path; cbn; intuition discriminate. Qed.

Theorem native_nonrequest_file_path_refuses u :
  method_used u <> ReadIter -> method_used u <> WriteIter ->
  method_used u <> FileSync -> route_use u = Refused.
Proof. destruct u as [m ? ? ? ? ?]; destruct m; cbn; intuition. Qed.

Theorem native_changed_file_flags_cannot_open_an_io_bypass u :
  direct_now u = false -> route_use u = Refused.
Proof. destruct u as [m d ? ? ? ?]; destruct m,d; cbn; intuition discriminate. Qed.

Theorem native_inherited_kernel_iterator_cannot_submit u :
  method_used u <> FileSync -> user_pages u = false -> route_use u = Refused.
Proof. destruct u as [m d p ? ? ?]; destruct m,d,p; cbn; intuition discriminate. Qed.

Theorem native_short_direct_result_never_falls_back g u got decide :
  file_result g u got decide false = false.
Proof. unfold file_result. now destruct (route_use u). Qed.

Theorem native_fd_sync_requires_ordered_flush g u got decide exact :
  method_used u = FileSync -> file_result g u got decide exact = true ->
  kind got = Flush /\ pending g = Some got /\ decide = true.
Proof.
  intros H E. unfold file_result, route_use in E. rewrite H in E.
  destruct (direct_now u); try discriminate.
  repeat rewrite andb_true_iff in E. destruct E as [[_ F] C].
  apply same_op_exact in F. apply native_success_needs_open_exact_attachment in C
    as [_ [P D]]. auto.
Qed.

Theorem native_no_file_success_after_recall g u got decide exact :
  file_result (recall g) u got decide exact = false.
Proof.
  unfold file_result. destruct (route_use u); try reflexivity.
  rewrite native_recall_blocks_publication; cbn; apply andb_false_r.
Qed.

Print Assumptions native_direct_open_excludes_internal_and_partition.
Print Assumptions native_nonrequest_file_path_refuses.
Print Assumptions native_changed_file_flags_cannot_open_an_io_bypass.
Print Assumptions native_inherited_kernel_iterator_cannot_submit.
Print Assumptions native_short_direct_result_never_falls_back.
Print Assumptions native_fd_sync_requires_ordered_flush.
Print Assumptions native_no_file_success_after_recall.
