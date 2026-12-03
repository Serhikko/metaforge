using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using DocumentFormat.OpenXml;
using DocumentFormat.OpenXml.Packaging;
using DocumentFormat.OpenXml.Validation;

namespace MetaForge.OoxmlValidator;

internal static class Program
{
    private static readonly HashSet<string> SupportedExtensions =
        new HashSet<string>(StringComparer.OrdinalIgnoreCase) { ".docx", ".xlsx", ".pptx" };

    public static int Main(string[] args)
    {
        if (args.Length < 1)
        {
            Console.Error.WriteLine("Usage: OoxmlValidator <outputs-dir> [--baseline <fixtures-dir>]");
            return 2;
        }

        string outputsDir = args[0];
        string? baselineDir = null;
        for (int i = 1; i < args.Length; i++)
        {
            if (args[i] == "--baseline" && i + 1 < args.Length)
            {
                baselineDir = args[++i];
            }
        }

        if (!Directory.Exists(outputsDir))
        {
            Console.Error.WriteLine($"Outputs directory not found: {outputsDir}");
            return 2;
        }

        var validator = new OpenXmlValidator(FileFormatVersions.Microsoft365);

        if (baselineDir is not null && Directory.Exists(baselineDir))
        {
            Console.WriteLine("=== Baseline untouched Microsoft 365 fixtures ===");
            foreach (string file in ListPackages(baselineDir))
            {
                var errs = ValidateFile(validator, file);
                Console.WriteLine($"BASELINE {Path.GetFileName(file),-32} errors={errs.Count}");
                foreach (ValidationErrorInfo err in errs)
                {
                    PrintError("  ", err);
                }
            }
            Console.WriteLine();
        }

        Console.WriteLine("=== MetaForge cleaned and edited outputs (Open XML SDK Microsoft365) ===");
        List<string> outputFiles = ListPackages(outputsDir);
        if (outputFiles.Count < 9)
        {
            Console.Error.WriteLine($"Expected at least 9 OOXML outputs in {outputsDir}, found {outputFiles.Count}.");
            return 1;
        }

        int failedFiles = 0;
        int totalErrors = 0;
        foreach (string file in outputFiles)
        {
            List<ValidationErrorInfo> errs;
            try
            {
                errs = ValidateFile(validator, file);
            }
            catch (Exception ex)
            {
                failedFiles++;
                totalErrors++;
                Console.WriteLine($"FAIL     {Path.GetFileName(file),-32} exception={ex.GetType().Name}: {ex.Message}");
                continue;
            }

            if (errs.Count == 0)
            {
                Console.WriteLine($"PASS     {Path.GetFileName(file),-32} errors=0");
            }
            else
            {
                failedFiles++;
                totalErrors += errs.Count;
                Console.WriteLine($"FAIL     {Path.GetFileName(file),-32} errors={errs.Count}");
                foreach (ValidationErrorInfo err in errs)
                {
                    PrintError("  ", err);
                }
            }
        }

        Console.WriteLine($"OPENXML_SDK_RESULT files={outputFiles.Count} failed={failedFiles} total_errors={totalErrors}");
        return failedFiles == 0 ? 0 : 1;
    }

    private static List<string> ListPackages(string dir)
    {
        return Directory
            .EnumerateFiles(dir)
            .Where(path => SupportedExtensions.Contains(Path.GetExtension(path)))
            .OrderBy(path => Path.GetFileName(path), StringComparer.OrdinalIgnoreCase)
            .ToList();
    }

    private static List<ValidationErrorInfo> ValidateFile(OpenXmlValidator validator, string path)
    {
        string ext = Path.GetExtension(path).ToLowerInvariant();
        switch (ext)
        {
            case ".docx":
                using (WordprocessingDocument doc = WordprocessingDocument.Open(path, false))
                {
                    return validator.Validate(doc).ToList();
                }
            case ".xlsx":
                using (SpreadsheetDocument sheet = SpreadsheetDocument.Open(path, false))
                {
                    return validator.Validate(sheet).ToList();
                }
            case ".pptx":
                using (PresentationDocument deck = PresentationDocument.Open(path, false))
                {
                    return validator.Validate(deck).ToList();
                }
            default:
                throw new InvalidOperationException($"Unsupported extension: {ext}");
        }
    }

    private static void PrintError(string indent, ValidationErrorInfo err)
    {
        string partUri = err.Part?.Uri.ToString() ?? "(package)";
        string xpath = err.Path?.XPath ?? "(no xpath)";
        Console.WriteLine($"{indent}[{err.ErrorType}] {err.Id} part={partUri} xpath={xpath} : {err.Description}");
    }
}
