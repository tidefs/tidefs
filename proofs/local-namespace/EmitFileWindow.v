(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String NArith.
Require Import FileWindow.
Local Open Scope string_scope.
Fixpoint emit e := match e with Size=>"u64::from(size)"|FileBytes=>"u64::from(file_bytes)"|Offset=>"offset"|Sub a b=>emit a++".saturating_sub("++emit b++")"|Min a b=>emit a++".min("++emit b++")" end.
Definition arm action := match action with Empty=>"Ok(Vec::new())" | Fault=>"Err(Error::InvalidNamespace)" | Fetch _=>"{
        let bytes = reader.read_frame(&self.placement)?;
        // A nonempty range is within a single frame, so both indices fit usize.
        let start = offset as usize;
        let end = start + count as usize;
        Ok(bytes.get(start..end).ok_or(Error::InvalidNamespace)?.to_vec())
    }" end.
Definition render := "{
    let count = " ++ emit window ++ ";
    if count == 0 { " ++ arm (classify 0%N) ++ " } else " ++ arm (classify 1%N) ++ "
}".
Set Printing Width 2000.
Redirect "pin-read" Eval vm_compute in render.
