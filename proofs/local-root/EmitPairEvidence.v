(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String List.
Require Import PairEvidence.
Import ListNotations.
Local Open Scope string_scope.
Definition pat s var := match s with Empty=>"Slot::Blank" | Bad=>"Slot::Damaged" | Good=>"Slot::Valid("++var++")" end.
Definition pred t := match t with Identical=>"a == b" | BackupTwoAhead=>"a.root.stamp.generation.checked_add(2) == Some(b.root.stamp.generation)" end.
Definition result k := match k with
 | Unused=>"Ok(RetainedPair::Unused)" | LeftOnly=>"Ok(RetainedPair::Single(a))" | RightOnly=>"Ok(RetainedPair::Single(b))"
 | Mirrored=>"Ok(RetainedPair::Mirror(a))" | Rotation=>"Ok(RetainedPair::Rotation(a, b))"
 | Conflict=>"Err(Error::AmbiguousRoots)" | NoWitness=>"Err(Error::UnwitnessedRootPair { odd, observed: RootPair { primary: primary.observation(), backup: backup.observation() } })" end.
Fixpoint expr t := match t with Yield k=>result k | Branch q yes no=>
 "if "++pred q++" { "++expr yes++" } else "++ match no with Yield _=>"{ "++expr no++" }" | Branch _ _ _=>expr no end end.
Definition arm x y := "    ("++pat x "a"++", "++pat y "b"++") => "++expr (policy x y)++",".
Definition shapes := [Empty;Bad;Good].
Definition code := "match (primary, backup) {
"++String.concat "
" (flat_map (fun x=>map (arm x) shapes) shapes)++"
}".
Set Printing Width 2000.
Redirect "retain-pair" Eval vm_compute in code.
