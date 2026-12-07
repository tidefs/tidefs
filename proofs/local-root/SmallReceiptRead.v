(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Section Receipt.
  Context {byte result : Type}.
  Variable verify : list byte -> list byte -> result.

  Definition split_read (header tail : list byte) := verify header tail.

  (* The full window contains the same header and verified tail at this
     observation. Bytes after the decoded record are not passed to verify.
     Short/error cases retain the original split reader and its checks. *)
  Definition read_window (header tail : list byte) (window : option (list byte)) :=
    match window with
    | Some bytes => verify (firstn (length header) bytes)
                           (firstn (length tail) (skipn (length header) bytes))
    | None => split_read header tail
    end.

  Theorem joined_read_preserves_verified_result header tail unused :
    read_window header tail (Some (header ++ tail ++ unused)) = split_read header tail.
  Proof.
    unfold read_window, split_read.
    rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. rewrite app_nil_r.
    rewrite skipn_app, skipn_all, Nat.sub_diag. simpl.
    rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. now rewrite app_nil_r.
  Qed.

  Theorem incomplete_window_keeps_original_read header tail :
    read_window header tail None = split_read header tail.
  Proof. reflexivity. Qed.
End Receipt.

Definition admit_window (start bytes limit buffer : nat) :=
  (bytes <=? buffer) && (start + bytes <=? limit).

Theorem admitted_read_stays_in_buffer_and_member start bytes limit buffer :
  admit_window start bytes limit buffer = true ->
  bytes <= buffer /\ forall i, i < bytes -> start + i < limit.
Proof.
  unfold admit_window. intros H. apply andb_true_iff in H as [B E].
  apply Nat.leb_le in B, E. split; [exact B|intros; lia].
Qed.
