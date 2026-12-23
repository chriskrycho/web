use std::{error::Error, io, process::Command};

fn main() -> Result<(), Box<dyn Error>> {
   println!("cargo:rerun-if-changed=build.rs");
   println!("cargo:rerun-if-changed=../../.jj/repo/op_heads/heads");

   let output = Command::new("jj")
      .args([
         "log",
         "-r",
         "@",
         "--no-graph",
         "-T",
         "with(change_id.shortest(4), commit_id.shortest(6), |change, commit| \"[\" ++ change.prefix() ++ change.rest() ++ \" (\" ++ commit.prefix() ++ commit.rest() ++ \")]\")",
      ])
      .output()?;

   if !output.status.success() {
      return Err(
         io::Error::other(format!(
            "`jj log` failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
         ))
         .into(),
      );
   }

   let version = String::from_utf8(output.stdout)?;
   let version = version.trim();
   if version.is_empty() {
      return Err(io::Error::other("`jj log` returned an empty version").into());
   }

   println!("cargo:rustc-env=LX_VERSION={version}");
   Ok(())
}
