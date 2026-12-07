(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Lists.List Arith.PeanoNat.
Import ListNotations.
(* The renderer consumes this same list. Each ID yields its eight bytes in
   little-endian order; the digest yields the stored 32 bytes as-is. *)
Inductive source := SessionLE | OperationLE | TicketLE | HandleLE | DigestRaw.
Definition layout := [SessionLE; OperationLE; TicketLE; HandleLE; DigestRaw].
Definition width s := match s with DigestRaw => 32 | _ => 8 end.
Section Encode.
Context {byte:Type} (zero:byte) (get:source -> list byte).
Definition chunks := flat_map get layout.
(* zip into a zero-initialized fixed array; model both short and long inputs. *)
Definition encode := firstn 64 (chunks ++ repeat zero 64).
Lemma encode_exact : (forall s, length (get s) = width s) -> encode = chunks /\ length chunks = 64.
Proof.
  intro W. assert (L : length chunks = 64).
  { unfold chunks, layout. cbn [flat_map]. now rewrite !length_app, !W. }
  split; [|exact L]. unfold encode. rewrite <- L at 1. rewrite firstn_app, firstn_all, Nat.sub_diag. now rewrite app_nil_r.
Qed.
End Encode.
