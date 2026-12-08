(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* A physical span contains only the requested, consecutive frames in
   logical order. The media abstraction supplies the same bytes as individual
   reads on success; a failed span supplies no usable observations. *)
Section Read.
  Context {ref bytes payload : Type}.
  Variable read_one : ref -> bytes.
  Variable verify : ref -> bytes -> option payload.

  Definition individual refs := map (fun r => verify r (read_one r)) refs.
  Definition span refs observed :=
    match observed with
    | Some frames => map (fun p => verify (fst p) (snd p)) (combine refs frames)
    | None => individual refs
    end.

  Theorem span_preserves_verification refs observed :
    observed = None \/ observed = Some (map read_one refs) ->
    span refs observed = individual refs.
  Proof.
    intros [H | H]; rewrite H; [reflexivity|].
    clear H. unfold span, individual.
    induction refs as [|r tail IH]; simpl; [reflexivity|].
    now rewrite IH.
  Qed.
End Read.
