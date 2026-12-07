(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle ReceiptTree PlanPath HashLoadTree LeafTree MixRound MixPath MixSite MixValue MixStore FoldValue ChunkGuard ChunkTree.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
Definition pair_children {sg} : act (256::sg) 512 := LoweredSyntax.Binop (PrimTyped.Concat 256 256)
 (LoweredSyntax.Var "cv" (MemberHd 256 _)) (LoweredSyntax.Read P0 (Hash FrameHash.EarlierLeaf)).
Definition parent_term : term 512 := Term (Push (Push site_scope site_body) xor_halves) pair_children.
Lemma even_source : follow (Hash FrameHash.EarlierLeaf) earlier_plan Sample (pair_path false) None = ([],Some cv_term).
Proof. vm_compute; reflexivity. Qed.
Lemma odd_source : follow (Hash FrameHash.Message) msg_plan Sample (pair_path true) None = ([],Some parent_term).
Proof. vm_compute; reflexivity. Qed.
Lemma child_binding {sg} (s:state) b (g:prefix sg) (a:act sg 512) :
 value (Hash FrameHash.Message) s b None (Some (Term (Push (Push g a) xor_halves) pair_children)) =
 Some (vect_app s.[Hash FrameHash.EarlierLeaf] (fold_cv (obs s a (restore s b g)))).
Proof. reflexivity. Qed.
Local Opaque site_body site_scope outer_scope obs restore mix_round fold_cv.
Lemma child_value (s:state) b : value (Hash FrameHash.Message) s b None (Some parent_term) =
 Some (vect_app s.[Hash FrameHash.EarlierLeaf] (seventh s.[Hash FrameHash.MixState] s.[Hash FrameHash.Message])).
Proof. refine (eq_trans (child_binding s b site_scope site_body) _). apply (f_equal (fun v => Some (vect_app s.[Hash FrameHash.EarlierLeaf] (fold_cv v)))).
 refine (eq_trans (f_equal (obs s site_body) (bound_message s b)) _). exact (site_value s _ (restore s b outer_scope)). Qed.
