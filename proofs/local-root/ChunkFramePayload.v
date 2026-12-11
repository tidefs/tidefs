(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

Inductive codec := Plain | Zstd | Lz4.
Inductive refusal := InvalidPolicy | CodecUnavailable.

Section Frame.
Context {byte identity : Type}.
(* The header builder receives the same identity, algorithm and stored
   length. The compression library's result is an input to this model. *)
Variable header : identity -> codec -> nat -> list byte.

Inductive payload := BorrowedPlain | OwnedCompressed (alg : codec) (bytes : list byte).

Definition select (alg : codec) (valid enabled : bool) (threshold : nat) (input : list byte)
    (compressed : option (list byte)) : payload + refusal :=
  if valid then
    match alg with
    | Plain => inl BorrowedPlain
    | Zstd | Lz4 =>
        if enabled then
          if threshold <=? length input then
            match compressed with
            | Some bytes =>
                if length bytes + threshold <? length input then
                  inl (OwnedCompressed alg bytes)
                else inl BorrowedPlain
            | None => inl BorrowedPlain
            end
          else inl BorrowedPlain
        else inr CodecUnavailable
    end
  else inr InvalidPolicy.

Definition append_frame id alg (stored : list byte) :=
  header id alg (length stored) ++ stored.

(* The predecessor copies the input into a temporary owned buffer on
   every plaintext branch. List append with [] models that copy's bytes. *)
Definition old_frame id (input : list byte) (choice : payload + refusal) :=
  match choice with
  | inl BorrowedPlain => inl (append_frame id Plain (input ++ []))
  | inl (OwnedCompressed alg bytes) => inl (append_frame id alg bytes)
  | inr error => inr error
  end.

Definition borrowed_frame id (input : list byte) (choice : payload + refusal) :=
  match choice with
  | inl BorrowedPlain => inl (append_frame id Plain input)
  | inl (OwnedCompressed alg bytes) => inl (append_frame id alg bytes)
  | inr error => inr error
  end.

Theorem same_frame_and_refusal id alg valid enabled threshold input compressed :
  let choice := select alg valid enabled threshold input compressed in
  borrowed_frame id input choice = old_frame id input choice.
Proof.
  cbn zeta. destruct (select alg valid enabled threshold input compressed)
    as [[|selected bytes]|error]; simpl; now rewrite ?app_nil_r.
Qed.

Theorem invalid_policy_precedes_feature_refusal id alg enabled threshold input compressed :
  borrowed_frame id input (select alg false enabled threshold input compressed) = inr InvalidPolicy.
Proof. reflexivity. Qed.

Theorem compression_requires_strict_savings alg threshold input bytes :
  alg <> Plain -> length bytes + threshold = length input ->
  select alg true true threshold input (Some bytes) = inl BorrowedPlain.
Proof.
  intros NotPlain Equal. destruct alg; [contradiction| |]; simpl;
    destruct (threshold <=? length input); simpl; now rewrite ?Equal, ?Nat.ltb_irrefl.
Qed.

End Frame.

Print Assumptions same_frame_and_refusal.
Print Assumptions invalid_policy_precedes_feature_refusal.
Print Assumptions compression_requires_strict_savings.
