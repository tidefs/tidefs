(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify ReadPort WriteProjection SlotIdentity SlotCycle ReceiptTree PlanPath HashLoadTree MixPath MixSite FoldValue ChunkGuard ChunkTree ChunkData ChunkRuns.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
(* For wide writes, check which expression the path saves independently
   of whether the guards picked that path. Both checks are required. *)
Lemma checked_triple {A} (t:list bool * bool * A) (v:A) : fst t = ([],true) ->
 (let '(r,_,w) := t in r=[] /\ w=v) -> t=([],true,v).
Proof. destruct t as [[q k] w]. intros [= -> ->] [_ ->]. reflexivity. Qed.
Lemma saved_on_path h p path (s:state) b u k : follow (Hash h) p Sample path None = ([],Some u) ->
 fst (run h p path s b) = ([],k) -> k = true -> projected h s b p None = value (Hash h) s b None (Some u).
Proof. intros Source Guards ->. pose proof (follow_sound (Hash h) s b None p Sample path None) as V.
 rewrite Source in V. apply (walk_sound (D:=reg_equal) s (Hash h) p (sample_ctx b) path None []).
 exact (checked_triple (run h p path s b) _ Guards V). Qed.
Lemma edge_write h p path (s:state) b k v : run h p path s b = ([],k,v) -> k=true -> projected h s b p None = v.
Proof. intros Run Ok. apply (walk_sound (D:=reg_equal) s (Hash h) p (sample_ctx b) path None []).
 exact (eq_trans Run (f_equal (fun k => ((@nil bool),k,v)) Ok)). Qed.
Local Opaque follow walk cv_term parent_term earlier_plan msg_plan projected seventh.
Lemma saved_left (s:state) b : pair_guards s b false = true -> projected FrameHash.EarlierLeaf s b earlier_plan None =
 Some (seventh s.[Hash FrameHash.MixState] s.[Hash FrameHash.Message]).
Proof. intro OK. refine (eq_trans (saved_on_path _ _ _ _ _ _ _ even_source (leaf_tests _ _) OK) _).
 exact (fold_value s b). Qed.
Lemma loaded_children (s:state) b : pair_guards s b true = true -> projected FrameHash.Message s b msg_plan None =
 Some (vect_app s.[Hash FrameHash.EarlierLeaf] (seventh s.[Hash FrameHash.MixState] s.[Hash FrameHash.Message])).
Proof. intro OK. exact (eq_trans (saved_on_path _ _ _ _ _ _ _ odd_source (parent_tests _ _) OK) (child_value s b)). Qed.
