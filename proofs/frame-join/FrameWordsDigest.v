(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify HashPair LeafSeed LeafStart MessageSchedule RoundCycle RoundHistory MixCycle FoldValue FoldHistory ChunkRuns ParentRuns ParentHistory BlockStep ChunkStream FrameDigest.
(* Decoder for this fixed frame size only. Words are oldest first here.
   Reject a short/long frame rather than silently hashing a padded prefix. *)
Fixpoint blocks_of (ws:list (bits 256)) : list (bits 512) := match ws with lo::hi::rest => vect_app lo hi :: blocks_of rest | _ => [] end.
Definition chunk_words i ws := chunk_cv i (blocks_of ws).
Definition digest_words (ws:list (bits 256)) : option (bits 256) :=
 if Nat.eqb (List.length ws) 128 then
 let a := firstn 32 ws in let xs := skipn 32 ws in
 let b := firstn 32 xs in let ys := skipn 32 xs in
 let c := firstn 32 ys in let d := skipn 32 ys in
 Some (seven root_seed (vect_app (seven parent_seed (vect_app (chunk_words 0 a) (chunk_words 1 b)))
                                 (seven parent_seed (vect_app (chunk_words 2 c) (chunk_words 3 d)))))
 else None.
Lemma wire_count ps : List.length (wire_words ps)=2 * List.length ps.
Proof. induction ps;cbn [wire_words List.length];lia. Qed.
Lemma wire_chunk i ps : chunk_words i (wire_words ps)=chunk_result i ps.
Proof. unfold chunk_words,chunk_result. apply f_equal. induction ps as [|p t IH];cbn [wire_words blocks_of List.map];[reflexivity|now rewrite IH]. Qed.
Lemma cut_chunk {A:Type} (a tail:list A) : List.length a=32 -> firstn 32 (a++tail)=a /\ skipn 32 (a++tail)=tail.
Proof. intro L. rewrite <- L. clear L. induction a as [|x xs IH]; cbn [List.length firstn skipn app]; [auto|]. destruct IH as [-> ->]. auto. Qed.
Local Opaque chunk_words chunk_result children seven chunk_cv parent_seed root_seed vect_app.
Theorem decode_four_chunks a b c d : List.length a=16 -> List.length b=16 -> List.length c=16 -> List.length d=16 ->
 digest_words (wire_words a ++ wire_words b ++ wire_words c ++ wire_words d) = Some (tree_result a b c d).
Proof. intros A B C D. unfold digest_words. rewrite !length_app,!wire_count,A,B,C,D. cbn [Nat.eqb].
 destruct (cut_chunk (wire_words a) (wire_words b++wire_words c++wire_words d) ltac:(rewrite wire_count,A;reflexivity)) as [A1 A2].
 destruct (cut_chunk (wire_words b) (wire_words c++wire_words d) ltac:(rewrite wire_count,B;reflexivity)) as [B1 B2].
 destruct (cut_chunk (wire_words c) (wire_words d) ltac:(rewrite wire_count,C;reflexivity)) as [C1 C2].
 rewrite A1,A2,B1,B2,C1,C2,!wire_chunk. reflexivity. Qed.
