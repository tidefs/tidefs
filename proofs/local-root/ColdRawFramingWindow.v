(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Stable media reads. A window is a cache only after a complete positioned
   read; a failed speculative read supplies no bytes to ordered replay. *)
Section Replay.
  Context {byte : Type}.
  Variable media : list byte.
  Definition observed position count := firstn count (skipn position media).
  Definition read window_start window_bytes exact_offset count :=
    match window_bytes with
    | Some bytes =>
        if (window_start <=? exact_offset) &&
           (exact_offset - window_start + count <=? length bytes)
        then firstn count (skipn (exact_offset - window_start) bytes)
        else observed exact_offset count
    | None => observed exact_offset count
    end.

  Lemma skip_window {A : Type} n (l : list A) k :
    k <= n -> skipn k (firstn n l) = firstn (n - k) (skipn k l).
  Proof.
    revert n l. induction k as [|k IH]; intros [|n] [|x l] H;
      try lia; simpl; try reflexivity; try now rewrite firstn_nil.
    now apply IH; lia.
  Qed.

  Theorem exact_slice_or_fallback start n offset count succeeded :
    read start (if succeeded : bool then Some (observed start n) else None)
         offset count = observed offset count.
  Proof.
    destruct succeeded; [|reflexivity]. unfold read.
    destruct (_ && _) eqn:Cached; [|reflexivity].
    apply andb_true_iff in Cached as [Start Fits].
    apply Nat.leb_le in Start, Fits.
    unfold observed in *. pose proof (firstn_le_length n (skipn start media)).
    rewrite skip_window by lia.
    rewrite firstn_firstn, Nat.min_l by lia.
    rewrite skipn_skipn. f_equal. f_equal. lia.
  Qed.
End Replay.

(* The small native verifier can consume one exact frame: header, payload,
   footer and trailer at the same checked offsets as the split reader. A
   complete observation is still untrusted until the same verifier accepts
   all four slices. A failed transfer contributes no bytes. *)
Section NativeFrame.
  Context {byte verdict : Type}.
  Variable media : list byte.
  Variable verify : list byte -> list byte -> list byte -> list byte -> verdict.

  Definition native_frame start h p f t transfer :=
    let read_at := read media start
      (if transfer : bool then Some (observed media start (h + p + f + t)) else None) in
    verify (read_at start h) (read_at (start + h) p)
           (read_at (start + h + p) f) (read_at (start + h + p + f) t).

  Theorem native_small_frame_same_verdict start h p f t transfer :
    native_frame start h p f t transfer = native_frame start h p f t false.
  Proof. unfold native_frame; repeat rewrite exact_slice_or_fallback; reflexivity. Qed.
End NativeFrame.

Print Assumptions native_small_frame_same_verdict.
